use std::net::{IpAddr, SocketAddr, TcpListener};
use std::process::Command;
use std::sync::LazyLock;

use super::{
    BootstrapDependencies, compliance_tests::fixture_metadata, database_login::DatabaseSettings,
    run_app_with_compliance_loader,
};
use crate::{AppError, AppResult, startup_exit_code};
use anyhow::Result;
use revaer_config::{AppAuthMode, AppMode, ConfigService, SettingsChangeset, SettingsFacade};
use revaer_data::baseline::verify_runtime_pool;
use revaer_test_support::postgres::{AdminKind, FirstStartServer, ServerState, start_postgres};
use sqlx::{Connection, PgConnection};
use tokio::sync::{Mutex, MutexGuard};
use tokio::time::{Duration, timeout};

static BOOTSTRAP_TEST_MUTEX: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
const BOOTSTRAP_BIND_FAILURE_TIMEOUT: Duration = Duration::from_secs(30);
const E2E_SERVING_ENTRY: &str = "bootstrap::runtime_tests::e2e_serving_entry";
const E2E_SERVING_ENV: &str = "REVAER_E2E_SERVING_ENTRY";

#[cfg(unix)]
async fn save_listener(service: &ConfigService, mode: AppMode, address: SocketAddr) -> Result<()> {
    let mut profile = service.get_app_profile().await?;
    profile.mode = mode;
    profile.bind_addr = address.ip();
    profile.http_port = i32::from(address.port());
    service
        .apply_changeset(
            "tester",
            "signal-shutdown-listener",
            SettingsChangeset {
                app_profile: Some(profile),
                ..SettingsChangeset::default()
            },
        )
        .await?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn e2e_serving_joins_runtime_on_unix_shutdown_signals() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;
    let service = ConfigService::new(postgres.connection_string()).await?;
    // 192.0.2.1 belongs to no machine, so listening on it fails. The configured
    // address counts only once setup is finished.
    for (signal, mode, saved, configured) in [
        (
            rustix::process::Signal::TERM,
            AppMode::Setup,
            [127, 0, 0, 1],
            "192.0.2.1",
        ),
        (
            rustix::process::Signal::INT,
            AppMode::Active,
            [192, 0, 2, 1],
            "127.0.0.1",
        ),
    ] {
        let workspace = tempfile::TempDir::new()?;
        let reserved = TcpListener::bind(("127.0.0.1", 0))?;
        let address = reserved.local_addr()?;
        save_listener(
            &service,
            mode,
            SocketAddr::new(IpAddr::from(saved), address.port()),
        )
        .await?;
        drop(reserved);
        let child = serve_child(postgres.connection_string(), workspace.path(), configured)?;
        wait_until_serving(address).await?;
        let output = stop_child(child, signal).await?;
        let diagnostic = format!(
            "{}{}",
            String::from_utf8(output.stdout)?,
            String::from_utf8(output.stderr)?
        );
        assert!(output.status.success(), "{diagnostic}");
        assert!(
            diagnostic.contains("process shutdown requested"),
            "{diagnostic}"
        );
        assert!(
            diagnostic.contains("media runtime shutdown requested"),
            "{diagnostic}"
        );
        assert!(
            diagnostic.contains("API server shutdown complete"),
            "{diagnostic}"
        );
        workspace.close()?;
    }
    // The seal keeps the version this server really has, whichever release it is.
    let server: i32 = service
        .pool()
        .acquire()
        .await?
        .server_version_num()
        .ok_or_else(|| anyhow::anyhow!("server reported no version"))?
        .try_into()?;
    let baseline = verify_runtime_pool(service.pool()).await?;
    assert_eq!(baseline.postgres_version_num(), server);
    drop(service);
    postgres.close()?;
    Ok(())
}

#[cfg(unix)]
fn serve_child(
    database_url: &str,
    workspace: &std::path::Path,
    bind_addr: &str,
) -> Result<tokio::process::Child> {
    Ok(tokio::process::Command::new(std::env::current_exe()?)
        .args(["--exact", E2E_SERVING_ENTRY, "--nocapture"])
        .env(E2E_SERVING_ENV, "1")
        .env("DATABASE_URL", database_url)
        .env("REVAER_MEDIA_WORKSPACE_ROOT", workspace)
        .env("REVAER_BIND_ADDR", bind_addr)
        .env("RUST_LOG", "info")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?)
}

#[cfg(unix)]
async fn wait_until_serving(address: SocketAddr) -> Result<()> {
    timeout(BOOTSTRAP_BIND_FAILURE_TIMEOUT, async {
        let client = reqwest::Client::new();
        loop {
            match client.get(format!("http://{address}/health")).send().await {
                Ok(response) => {
                    assert_eq!(response.status(), reqwest::StatusCode::OK);
                    return Ok(());
                }
                Err(error) if error.is_connect() => tokio::task::yield_now().await,
                Err(error) => return Err(error.into()),
            }
        }
    })
    .await?
}

#[cfg(unix)]
async fn stop_child(
    child: tokio::process::Child,
    signal: rustix::process::Signal,
) -> Result<std::process::Output> {
    let pid = child
        .id()
        .ok_or_else(|| anyhow::anyhow!("serving child exited"))?;
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid)?)
        .ok_or_else(|| anyhow::anyhow!("invalid serving child PID"))?;
    rustix::process::kill_process(pid, signal)?;
    Ok(timeout(BOOTSTRAP_BIND_FAILURE_TIMEOUT, child.wait_with_output()).await??)
}

/// Send one request without a body, or with JSON, and return its status and text.
#[cfg(unix)]
async fn post(
    address: SocketAddr,
    path: &str,
    header: Option<(&str, &str)>,
    body: Option<&serde_json::Value>,
) -> Result<(u16, String)> {
    let mut request = reqwest::Client::new().post(format!("http://{address}{path}"));
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(serde_json::to_vec(body)?);
    }
    let response = request.send().await?;
    Ok((response.status().as_u16(), response.text().await?))
}

/// Start and finish setup on this machine, and return the owner's new key.
#[cfg(unix)]
async fn finish_setup(service: &ConfigService, address: SocketAddr) -> Result<String> {
    let (status, body) = post(address, "/admin/setup/start", None, None).await?;
    assert_eq!(status, 200, "{body}");
    let started: revaer_api::models::SetupStartResponse = serde_json::from_str(&body)?;
    let mut profile = service.get_app_profile().await?;
    profile.auth_mode = AppAuthMode::ApiKey;
    let (status, body) = post(
        address,
        "/admin/setup/complete",
        Some(("x-revaer-setup-token", &started.token)),
        Some(&serde_json::json!({ "app_profile": profile })),
    )
    .await?;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str::<serde_json::Value>(&body)?["api_key"]
        .as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow::anyhow!("setup returned no key"))
}

/// The address other machines would use. Connecting a datagram socket sends nothing.
#[cfg(unix)]
fn network_address() -> Result<IpAddr> {
    let probe = std::net::UdpSocket::bind(("0.0.0.0", 0))?;
    probe.connect(("192.0.2.1", 9))?;
    let address = probe.local_addr()?.ip();
    anyhow::ensure!(!address.is_loopback(), "this test needs a network address");
    Ok(address)
}

#[cfg(unix)]
#[tokio::test]
async fn factory_reset_keeps_setup_closed_to_the_network_until_a_restart() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;
    let service = ConfigService::new(postgres.connection_string()).await?;
    let workspace = tempfile::TempDir::new()?;
    let reserved = TcpListener::bind(("127.0.0.1", 0))?;
    let local = reserved.local_addr()?;
    save_listener(&service, AppMode::Setup, local).await?;
    drop(reserved);
    let serve = || serve_child(postgres.connection_string(), workspace.path(), "0.0.0.0");
    let terminate = rustix::process::Signal::TERM;

    let child = serve()?;
    wait_until_serving(local).await?;
    let key = finish_setup(&service, local).await?;
    assert!(stop_child(child, terminate).await?.status.success());

    let child = serve()?;
    let network = SocketAddr::new(network_address()?, local.port());
    wait_until_serving(network).await?;
    let (status, body) = post(
        network,
        "/admin/factory-reset",
        Some(("x-revaer-api-key", &key)),
        Some(&serde_json::json!({ "confirm": "factory reset" })),
    )
    .await?;
    assert_eq!(status, 204, "{body}");
    assert_eq!(service.get_app_profile().await?.mode, AppMode::Setup);

    // Behind a published container port a stranger's call may look local, so both are refused.
    for address in [network, local] {
        let (status, body) = post(address, "/admin/setup/start", None, None).await?;
        assert_eq!(status, 409, "{body}");
        assert!(body.contains("restart Revaer"), "{body}");
    }
    assert_eq!(postgres.setup_code_count().await?, 0);
    let code = service
        .issue_setup_token(Duration::from_mins(10), "tester")
        .await?
        .plaintext;
    for address in [network, local] {
        let (status, body) = post(
            address,
            "/admin/setup/complete",
            Some(("x-revaer-setup-token", &code)),
            Some(&serde_json::json!({})),
        )
        .await?;
        assert_eq!(status, 409, "{body}");
        assert!(body.contains("restart Revaer"), "{body}");
    }
    service.validate_setup_token(&code).await?;
    assert_eq!(service.get_app_profile().await?.mode, AppMode::Setup);
    assert!(!service.has_api_keys().await?);
    assert!(stop_child(child, terminate).await?.status.success());

    // The reset also forgot the port, so only that is put back before the restart.
    let saved = service.get_app_profile().await?.bind_addr;
    assert!(saved.is_loopback());
    save_listener(
        &service,
        AppMode::Setup,
        SocketAddr::new(saved, local.port()),
    )
    .await?;
    let child = serve()?;
    wait_until_serving(local).await?;
    let unreachable = reqwest::Client::new()
        .get(format!("http://{network}/health"))
        .send()
        .await;
    assert!(unreachable.is_err_and(|error| error.is_connect()));
    let key = finish_setup(&service, local).await?;
    assert!(!key.is_empty());
    assert_eq!(service.get_app_profile().await?.mode, AppMode::Active);
    assert!(stop_child(child, terminate).await?.status.success());

    drop(service);
    postgres.close()
}

#[tokio::test]
#[ignore = "requires rv db-version-test and a PostgreSQL server older than 18"]
async fn older_postgres_is_refused_by_startup_and_by_the_schema() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    let mut postgres = start_postgres()?;
    let connection = PgConnection::connect(postgres.connection_string()).await?;
    let server = connection
        .server_version_num()
        .ok_or_else(|| anyhow::anyhow!("server reported no version"))?;
    connection.close().await?;
    let message = format!(
        "PostgreSQL {}.{} is not supported; Revaer needs PostgreSQL 18 or newer",
        server / 10_000,
        server % 10_000
    );

    let workspace = tempfile::TempDir::new()?;
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", E2E_SERVING_ENTRY, "--nocapture"])
        .env(E2E_SERVING_ENV, "1")
        .env("DATABASE_URL", postgres.connection_string())
        .env("REVAER_MEDIA_WORKSPACE_ROOT", workspace.path())
        .output()?;
    let diagnostic = String::from_utf8(output.stderr)?;
    assert!(!output.status.success(), "{diagnostic}");
    assert!(diagnostic.contains(&message), "{diagnostic}");

    let refused = BootstrapDependencies::from_database_url_with_workspace_root(
        postgres.connection_string().to_owned(),
        workspace.path().to_path_buf(),
        fixture_metadata()?,
    )
    .await
    .map(drop);
    let mut printed = Vec::new();
    assert_eq!(
        startup_exit_code(refused, &mut printed),
        std::process::ExitCode::FAILURE
    );
    assert_eq!(
        String::from_utf8(printed)?,
        format!("Revaer could not start: {message}\n")
    );

    let server = FirstStartServer::start(AdminKind::Limited).await?;
    let password_file = workspace.path().join("admin-password");
    std::fs::write(&password_file, server.admin_password())?;
    let settings = DatabaseSettings {
        database_url: None,
        admin_url: Some(server.admin_url().to_owned()),
        admin_password_file: Some(password_file),
        saved_login: workspace.path().join("database.json"),
        database: server.database().to_owned(),
    };
    let refused = settings.resolve().await.err();
    assert_eq!(
        refused.map(|error| error.to_string()),
        Some(message.clone())
    );
    assert_eq!(server.state().await?, ServerState::default());
    assert!(!workspace.path().join("database.json").exists());
    server.close().await?;

    let sealed = postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await;
    let refused = sealed
        .err()
        .ok_or_else(|| anyhow::anyhow!("an older server was sealed"))?;
    assert_eq!(
        refused.to_string(),
        format!("loading the schema failed (SQLSTATE P0001): {message}")
    );

    postgres
        .apply_fixture_script(
            include_str!("../../../../scripts/tests/database-older-server-unsealed.sql"),
            &[],
        )
        .await?;
    postgres.close()
}

/// Startup prints the error's debug form and may log its causes, so none of them may
/// carry any part of the connection string.
#[tokio::test]
async fn startup_failures_never_name_the_database_password() -> Result<()> {
    const PASSWORD: &str = "do-not-print-this";
    let _guard = bootstrap_test_guard().await;
    let postgres = start_postgres()?;
    let mut unsealed = reqwest::Url::parse(postgres.connection_string())?;
    if unsealed.password().is_none() {
        unsealed
            .set_password(Some(PASSWORD))
            .map_err(|()| anyhow::anyhow!("test database URL takes no password"))?;
    }
    let mut unknown_login = unsealed.clone();
    unknown_login
        .set_username("revaer_unknown_login")
        .map_err(|()| anyhow::anyhow!("test database URL takes no login"))?;
    unknown_login
        .set_password(Some(PASSWORD))
        .map_err(|()| anyhow::anyhow!("test database URL takes no password"))?;
    let hangs_up = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = hangs_up.local_addr()?;
    let hanging_up = tokio::spawn(async move { while hangs_up.accept().await.is_ok() {} });

    let unsealed_password = unsealed
        .password()
        .ok_or_else(|| anyhow::anyhow!("test database URL has no password"))?
        .to_owned();

    for (case, password, database_url) in [
        (
            "an unescaped slash in the password",
            PASSWORD,
            format!("postgres://owner:{PASSWORD}/rest@127.0.0.1/revaer"),
        ),
        (
            "a port that is not a number",
            PASSWORD,
            format!("postgres://owner:{PASSWORD}@127.0.0.1:port/revaer"),
        ),
        (
            "a server that hangs up",
            PASSWORD,
            format!("postgres://owner:{PASSWORD}@{address}/revaer"),
        ),
        ("an unknown login", PASSWORD, unknown_login.to_string()),
        (
            "a database without the schema",
            unsealed_password.as_str(),
            unsealed.to_string(),
        ),
    ] {
        assert!(database_url.contains(password), "{case}");
        let workspace = tempfile::TempDir::new()?;
        let error = timeout(
            BOOTSTRAP_BIND_FAILURE_TIMEOUT,
            BootstrapDependencies::from_database_url_with_workspace_root(
                database_url,
                workspace.path().to_path_buf(),
                fixture_metadata()?,
            ),
        )
        .await?
        .err()
        .ok_or_else(|| anyhow::anyhow!("startup accepted {case}"))?;
        assert!(matches!(error, AppError::Config { .. }), "{case}");
        let mut printed = format!("{error:?}");
        let mut cause: Option<&dyn std::error::Error> = Some(&error);
        while let Some(current) = cause {
            printed.push('\n');
            printed.push_str(&current.to_string());
            cause = current.source();
        }
        assert!(!printed.contains(password), "{case} printed the password");
        assert!(!printed.contains("://"), "{case} printed the address");
        workspace.close()?;
    }
    hanging_up.abort();
    postgres.close()
}

#[test]
fn e2e_serving_entry() -> Result<()> {
    let selection = std::env::var_os(E2E_SERVING_ENV);
    if selection.is_none() {
        // Ordinary Rust runs exercise the launch guards, not a detached server.
        for (selection, exact, diagnostic) in [
            ("invalid", true, "invalid E2E serving selection"),
            ("1", false, "E2E serving entry requires exact selection"),
            ("1", true, "E2E serving entry requires DATABASE_URL"),
        ] {
            let mut child = Command::new(std::env::current_exe()?);
            if exact {
                child.arg("--exact");
            }
            let output = child
                .args([E2E_SERVING_ENTRY, "--nocapture"])
                .env(E2E_SERVING_ENV, selection)
                .env_remove("DATABASE_URL")
                .output()?;
            assert!(!output.status.success());
            assert!(String::from_utf8(output.stderr)?.contains(diagnostic));
        }
        return Ok(());
    }
    anyhow::ensure!(
        selection.as_deref() == Some(std::ffi::OsStr::new("1")),
        "invalid E2E serving selection"
    );
    anyhow::ensure!(
        std::env::args()
            .skip(1)
            .eq(["--exact", E2E_SERVING_ENTRY, "--nocapture"]),
        "E2E serving entry requires exact selection"
    );
    let database_url = std::env::var("DATABASE_URL")
        .map_err(|_| anyhow::anyhow!("E2E serving entry requires DATABASE_URL"))?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run_app_with_database_url(database_url))?;
    Ok(())
}

#[tokio::test]
async fn e2e_serving_preserves_setup_configuration() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_E2E_SETUP").is_none() {
        let mut postgres = start_postgres()?;
        postgres
            .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
            .await?;
        let result = run_bootstrap_child(
            "e2e_serving_preserves_setup_configuration",
            &[
                ("REVAER_BOOTSTRAP_CHILD_E2E_SETUP", "1"),
                ("DATABASE_URL", postgres.connection_string()),
            ],
            &[],
        );
        postgres.close()?;
        return result;
    }

    let database_url = std::env::var("DATABASE_URL")?;
    let service = ConfigService::new(database_url.clone()).await?;
    let reserved = TcpListener::bind(("127.0.0.1", 0))?;
    let address = reserved.local_addr()?;
    let mut profile = service.get_app_profile().await?;
    assert_eq!(profile.mode, AppMode::Setup);
    let expected_auth = profile.auth_mode;
    profile.http_port = i32::from(address.port());
    service
        .apply_changeset(
            "tester",
            "e2e-isolated-listener",
            SettingsChangeset {
                app_profile: Some(profile),
                ..SettingsChangeset::default()
            },
        )
        .await?;
    drop(reserved);

    let mut serving = tokio::process::Command::new(std::env::current_exe()?)
        .args(["--exact", E2E_SERVING_ENTRY, "--nocapture"])
        .env(E2E_SERVING_ENV, "1")
        .env("DATABASE_URL", database_url)
        .kill_on_drop(true)
        .spawn()?;
    let requests = async {
        let client = reqwest::Client::new();
        loop {
            match client.get(format!("http://{address}/health")).send().await {
                Ok(response) => {
                    assert_eq!(response.status(), reqwest::StatusCode::OK);
                    let health: revaer_api::models::HealthResponse =
                        serde_json::from_slice(&response.bytes().await?)?;
                    assert_eq!(health.mode, "setup");
                    assert_eq!(health.database.status, "ok");
                    break;
                }
                Err(error) if error.is_connect() => tokio::task::yield_now().await,
                Err(error) => return Err(error.into()),
            }
        }
        let profile = service.get_app_profile().await?;
        assert_eq!(profile.mode, AppMode::Setup);
        assert_eq!(profile.auth_mode, expected_auth);
        assert_eq!(profile.http_port, i32::from(address.port()));
        anyhow::Ok(())
    };
    let result = tokio::select! {
        result = serving.wait() => anyhow::bail!("E2E application stopped before checks completed: {result:?}"),
        result = timeout(BOOTSTRAP_BIND_FAILURE_TIMEOUT, requests) => result,
    };
    // Reap only this focused child; canonical E2E retains process-group teardown.
    serving.kill().await?;
    result??;
    Ok(())
}

async fn run_app() -> AppResult<()> {
    run_app_with_compliance_loader(None, fixture_metadata, &mut std::io::stderr()).await
}

async fn run_app_with_database_url(database_url: String) -> AppResult<()> {
    run_app_with_compliance_loader(Some(database_url), fixture_metadata, &mut std::io::stderr())
        .await
}

async fn bootstrap_test_guard() -> MutexGuard<'static, ()> {
    BOOTSTRAP_TEST_MUTEX.lock().await
}

// The parent owns fixture setup and cleanup; the child exercises real serving.
async fn run_compliance_success_child() -> Result<()> {
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;
    let result = run_bootstrap_child(
        "injected_compliance_reaches_serving_and_persisted_capabilities",
        &[
            ("REVAER_BOOTSTRAP_CHILD_COMPLIANCE_SUCCESS", "1"),
            ("DATABASE_URL", postgres.connection_string()),
        ],
        &[
            "REVAER_ENABLE_OTEL",
            "REVAER_SECRET_KEY_ID",
            "REVAER_SECRET_KEY",
        ],
    );
    postgres.close()?;
    result
}

#[tokio::test]
async fn injected_compliance_reaches_serving_and_persisted_capabilities() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_COMPLIANCE_SUCCESS").is_none() {
        return run_compliance_success_child().await;
    }

    let database_url = std::env::var("DATABASE_URL")?;
    let service = ConfigService::new(database_url.clone()).await?;
    let reserved = TcpListener::bind(("127.0.0.1", 0))?;
    let address = reserved.local_addr()?;
    let mut profile = service.get_app_profile().await?;
    profile.immutable_keys.clear();
    profile.mode = AppMode::Active;
    profile.auth_mode = revaer_config::AppAuthMode::NoAuth;
    profile.bind_addr = address.ip();
    profile.http_port = i32::from(address.port());
    service
        .apply_changeset(
            "tester",
            "c1-injected-compliance",
            SettingsChangeset {
                app_profile: Some(profile),
                ..SettingsChangeset::default()
            },
        )
        .await?;
    drop(reserved);

    let mut diagnostic = Vec::new();
    let mut loads = 0;
    {
        let app = run_app_with_compliance_loader(
            Some(database_url),
            || {
                loads += 1;
                fixture_metadata()
            },
            &mut diagnostic,
        );
        let requests = async {
            let client = reqwest::Client::new();
            let response = loop {
                match client
                    .get(format!("http://{address}/v1/media/compliance"))
                    .send()
                    .await
                {
                    Ok(response) => break response.error_for_status()?,
                    Err(error) if error.is_connect() => tokio::task::yield_now().await,
                    Err(error) => return Err(error.into()),
                }
            };
            let response: revaer_api::models::MediaComplianceResponse =
                serde_json::from_slice(&response.bytes().await?)?;
            assert_eq!(
                response.source_compliance_bundle_digest,
                fixture_metadata()?.digest()
            );
            assert_eq!(
                response.source_compliance_bundle_path,
                revaer_api::app::compliance::SOURCE_COMPLIANCE_BUNDLE_PATH
            );
            assert_eq!(response.license_mode, "redistributable-gplv3-runtime");
            let capabilities = client
                .get(format!("http://{address}/v1/media/capabilities"))
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?;
            let capabilities: revaer_api::models::MediaCapabilityLatestResponse =
                serde_json::from_slice(&capabilities)?;
            let snapshot = capabilities
                .snapshot
                .ok_or_else(|| anyhow::anyhow!("startup did not persist real capabilities"))?;
            assert!(snapshot.media_capability_snapshot_id > 0);
            assert!(!snapshot.ffmpeg_version.is_empty());
            assert!(!snapshot.ffprobe_version.is_empty());
            assert!(!snapshot.codecs.is_empty());
            anyhow::Ok(())
        };
        tokio::select! {
            result = app => anyhow::bail!("application stopped before requests completed: {result:?}"),
            result = timeout(BOOTSTRAP_BIND_FAILURE_TIMEOUT, requests) => result??,
        }
        // Only this disposable test child cancels the serving future. Its Tokio
        // runtime and process own remaining workers; no production shutdown claim.
    }
    assert_eq!(loads, 1);
    assert!(diagnostic.is_empty());
    Ok(())
}

fn run_bootstrap_child(
    test_name: &str,
    envs: &[(&str, &str)],
    removed_envs: &[&str],
) -> Result<()> {
    let media_workspace = tempfile::tempdir()?;
    let mut command = Command::new(std::env::current_exe()?);
    command
        .env("REVAER_MEDIA_WORKSPACE_ROOT", media_workspace.path())
        .arg("--exact")
        .arg(format!("bootstrap::runtime_tests::{test_name}"))
        .arg("--nocapture");
    for (key, value) in envs {
        command.env(key, value);
    }
    for key in removed_envs {
        command.env_remove(key);
    }

    assert!(command.status()?.success(), "child bootstrap test failed");
    Ok(())
}

#[tokio::test]
async fn run_app_requires_database_url_env() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_MISSING_DATABASE_URL").is_some() {
        let err = timeout(Duration::from_secs(2), run_app())
            .await
            .expect("run_app should fail fast when DATABASE_URL is missing")
            .expect_err("missing DATABASE_URL should fail bootstrap");
        assert!(matches!(
            err,
            AppError::Startup {
                source: crate::StartupError::NoDatabase { interrupted: false }
            }
        ));
        return Ok(());
    }

    run_bootstrap_child(
        "run_app_requires_database_url_env",
        &[("REVAER_BOOTSTRAP_CHILD_MISSING_DATABASE_URL", "1")],
        &[
            "DATABASE_URL",
            "REVAER_SECRET_KEY_ID",
            "REVAER_SECRET_KEY",
            "REVAER_ENABLE_OTEL",
            "REVAER_OTEL_SERVICE_NAME",
            "REVAER_OTEL_EXPORTER",
        ],
    )
}

#[tokio::test]
async fn run_app_rejects_missing_secret_env_pair() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_MISSING_SECRET_ENV").is_some() {
        let err = timeout(Duration::from_secs(2), run_app())
            .await
            .expect("run_app should fail fast on partial secret session env")
            .expect_err("partial secret session env should fail bootstrap");
        assert!(matches!(
            err,
            AppError::MissingEnv {
                name: "REVAER_SECRET_KEY"
            }
        ));
        return Ok(());
    }

    run_bootstrap_child(
        "run_app_rejects_missing_secret_env_pair",
        &[
            ("REVAER_BOOTSTRAP_CHILD_MISSING_SECRET_ENV", "1"),
            ("DATABASE_URL", "postgres://unused"),
            ("REVAER_SECRET_KEY_ID", "key-id"),
        ],
        &["REVAER_SECRET_KEY"],
    )
}

#[tokio::test]
async fn run_app_rejects_empty_secret_env_value() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_EMPTY_SECRET_ENV").is_some() {
        let err = timeout(Duration::from_secs(2), run_app())
            .await
            .expect("run_app should fail fast on empty secret session env")
            .expect_err("empty secret session env should fail bootstrap");
        assert!(matches!(
            err,
            AppError::InvalidConfig {
                field: "REVAER_SECRET_KEY",
                reason: "empty",
                ..
            }
        ));
        return Ok(());
    }

    run_bootstrap_child(
        "run_app_rejects_empty_secret_env_value",
        &[
            ("REVAER_BOOTSTRAP_CHILD_EMPTY_SECRET_ENV", "1"),
            ("DATABASE_URL", "postgres://unused"),
            ("REVAER_SECRET_KEY_ID", "key-id"),
            ("REVAER_SECRET_KEY", "   "),
        ],
        &[],
    )
}

#[tokio::test]
async fn run_app_rejects_empty_secret_key_id_env_value() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_EMPTY_SECRET_KEY_ID").is_some() {
        let err = timeout(Duration::from_secs(2), run_app())
            .await
            .expect("run_app should fail fast on empty secret key id")
            .expect_err("empty secret key id should fail bootstrap");
        assert!(matches!(
            err,
            AppError::InvalidConfig {
                field: "REVAER_SECRET_KEY_ID",
                reason: "empty",
                ..
            }
        ));
        return Ok(());
    }

    run_bootstrap_child(
        "run_app_rejects_empty_secret_key_id_env_value",
        &[
            ("REVAER_BOOTSTRAP_CHILD_EMPTY_SECRET_KEY_ID", "1"),
            ("DATABASE_URL", "postgres://unused"),
            ("REVAER_SECRET_KEY_ID", "   "),
            ("REVAER_SECRET_KEY", "secret-value"),
        ],
        &[],
    )
}

#[tokio::test]
async fn run_app_reads_env_database_url_and_surfaces_bind_failures() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_ENV_BIND_CONFLICT").is_some() {
        let database_url = std::env::var("DATABASE_URL")
            .expect("child env-bind-conflict test requires DATABASE_URL");
        let reserved_listener = TcpListener::bind(("127.0.0.1", 0))?;
        let reserved_port = i32::from(reserved_listener.local_addr()?.port());

        let service = ConfigService::new(database_url.clone()).await?;
        let mut app_profile = service.get_app_profile().await?;
        app_profile.immutable_keys.clear();
        app_profile.mode = AppMode::Setup;
        app_profile.bind_addr = IpAddr::from([127, 0, 0, 1]);
        app_profile.http_port = reserved_port;
        service
            .apply_changeset(
                "tester",
                "bootstrap-env-bind-conflict",
                SettingsChangeset {
                    app_profile: Some(app_profile),
                    ..SettingsChangeset::default()
                },
            )
            .await?;

        let err = timeout(BOOTSTRAP_BIND_FAILURE_TIMEOUT, run_app())
            .await
            .expect("run_app should surface bind failure without serving")
            .expect_err("occupied socket should fail api server startup");
        assert!(matches!(err, AppError::ApiServer { .. }), "{err:?}");
        return Ok(());
    }

    // Exercise the runtime boundary with a sealed, least-privilege fixture.
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;

    let result = run_bootstrap_child(
        "run_app_reads_env_database_url_and_surfaces_bind_failures",
        &[
            ("REVAER_BOOTSTRAP_CHILD_ENV_BIND_CONFLICT", "1"),
            ("DATABASE_URL", postgres.connection_string()),
        ],
        &[
            "REVAER_ENABLE_OTEL",
            "REVAER_OTEL_SERVICE_NAME",
            "REVAER_OTEL_EXPORTER",
        ],
    );
    postgres.close()?;
    result
}

#[tokio::test]
async fn run_app_reads_secret_session_env_and_surfaces_bind_failures() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_SECRET_ENV_BIND_CONFLICT").is_some() {
        let database_url = std::env::var("DATABASE_URL")
            .expect("child secret-env bind-conflict test requires DATABASE_URL");
        let reserved_listener = TcpListener::bind(("127.0.0.1", 0))?;
        let reserved_port = i32::from(reserved_listener.local_addr()?.port());

        let service = ConfigService::new(database_url.clone()).await?;
        let mut app_profile = service.get_app_profile().await?;
        app_profile.immutable_keys.clear();
        app_profile.mode = AppMode::Setup;
        app_profile.bind_addr = IpAddr::from([127, 0, 0, 1]);
        app_profile.http_port = reserved_port;
        service
            .apply_changeset(
                "tester",
                "bootstrap-secret-env-bind-conflict",
                SettingsChangeset {
                    app_profile: Some(app_profile),
                    ..SettingsChangeset::default()
                },
            )
            .await?;

        let err = timeout(BOOTSTRAP_BIND_FAILURE_TIMEOUT, run_app())
            .await
            .expect("run_app should surface bind failure with secret session env")
            .expect_err("occupied socket should fail api server startup");
        assert!(matches!(err, AppError::ApiServer { .. }), "{err:?}");
        return Ok(());
    }

    // Exercise the runtime boundary with a sealed, least-privilege fixture.
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;

    let result = run_bootstrap_child(
        "run_app_reads_secret_session_env_and_surfaces_bind_failures",
        &[
            ("REVAER_BOOTSTRAP_CHILD_SECRET_ENV_BIND_CONFLICT", "1"),
            ("DATABASE_URL", postgres.connection_string()),
            ("REVAER_SECRET_KEY_ID", "  test-key  "),
            ("REVAER_SECRET_KEY", "  test-secret  "),
        ],
        &[],
    );
    postgres.close()?;
    result
}

#[tokio::test]
async fn run_app_with_database_url_rejects_public_setup_bind_from_persisted_config() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_PUBLIC_SETUP_BIND").is_some() {
        let database_url = std::env::var("DATABASE_URL")
            .expect("child public-setup-bind test requires DATABASE_URL");
        let service = ConfigService::new(database_url.clone()).await?;
        let mut app_profile = service.get_app_profile().await?;
        app_profile.immutable_keys.clear();
        app_profile.mode = AppMode::Setup;
        app_profile.bind_addr = IpAddr::from([192, 168, 10, 20]);
        service
            .apply_changeset(
                "tester",
                "bootstrap-public-bind",
                SettingsChangeset {
                    app_profile: Some(app_profile),
                    ..SettingsChangeset::default()
                },
            )
            .await?;
        let stored = service.get_app_profile().await?;
        assert_eq!(stored.mode, AppMode::Setup);
        assert_eq!(stored.bind_addr, IpAddr::from([192, 168, 10, 20]));

        let err = timeout(
            BOOTSTRAP_BIND_FAILURE_TIMEOUT,
            run_app_with_database_url(database_url),
        )
        .await
        .expect("bootstrap should fail fast instead of serving")
        .expect_err("public setup bind should fail validation");
        assert!(
            matches!(
                err,
                AppError::InvalidConfig {
                    field: "bind_addr",
                    reason: "non_loopback_in_setup",
                    ..
                }
            ),
            "unexpected bootstrap error: {err:?}"
        );
        return Ok(());
    }

    // Exercise the runtime boundary with a sealed, least-privilege fixture.
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;

    let result = run_bootstrap_child(
        "run_app_with_database_url_rejects_public_setup_bind_from_persisted_config",
        &[
            ("REVAER_BOOTSTRAP_CHILD_PUBLIC_SETUP_BIND", "1"),
            ("DATABASE_URL", postgres.connection_string()),
        ],
        &[],
    );
    postgres.close()?;
    result
}

#[tokio::test]
async fn run_app_with_database_url_surfaces_bind_failures_without_child_process() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_DIRECT_BIND_CONFLICT").is_some() {
        let database_url = std::env::var("DATABASE_URL")
            .expect("child direct bind-conflict test requires DATABASE_URL");
        let reserved_listener = TcpListener::bind(("127.0.0.1", 0))?;
        let reserved_port = i32::from(reserved_listener.local_addr()?.port());

        let service = ConfigService::new(database_url.clone()).await?;
        let mut app_profile = service.get_app_profile().await?;
        app_profile.immutable_keys.clear();
        app_profile.mode = AppMode::Setup;
        app_profile.bind_addr = IpAddr::from([127, 0, 0, 1]);
        app_profile.http_port = reserved_port;
        service
            .apply_changeset(
                "tester",
                "bootstrap-bind-conflict-direct",
                SettingsChangeset {
                    app_profile: Some(app_profile),
                    ..SettingsChangeset::default()
                },
            )
            .await?;

        let err = timeout(
            BOOTSTRAP_BIND_FAILURE_TIMEOUT,
            run_app_with_database_url(database_url),
        )
        .await
        .expect("bootstrap should surface bind failure without serving")
        .expect_err("occupied socket should fail api server startup");
        assert!(matches!(err, AppError::ApiServer { .. }), "{err:?}");
        return Ok(());
    }

    // Exercise the runtime boundary with a sealed, least-privilege fixture.
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;

    let result = run_bootstrap_child(
        "run_app_with_database_url_surfaces_bind_failures_without_child_process",
        &[
            ("REVAER_BOOTSTRAP_CHILD_DIRECT_BIND_CONFLICT", "1"),
            ("DATABASE_URL", postgres.connection_string()),
        ],
        &[],
    );
    postgres.close()?;
    result
}

#[tokio::test]
async fn run_app_with_database_url_rejects_zero_http_port_from_persisted_config() -> Result<()> {
    let _guard = bootstrap_test_guard().await;
    // Exercise the runtime boundary with a sealed, least-privilege fixture.
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;

    let service = ConfigService::new(postgres.connection_string()).await?;
    let mut app_profile = service.get_app_profile().await?;
    app_profile.immutable_keys.clear();
    app_profile.mode = AppMode::Setup;
    app_profile.bind_addr = IpAddr::from([127, 0, 0, 1]);
    app_profile.http_port = 0;
    let err = service
        .apply_changeset(
            "tester",
            "bootstrap-zero-port",
            SettingsChangeset {
                app_profile: Some(app_profile),
                ..SettingsChangeset::default()
            },
        )
        .await
        .expect_err("zero http_port should be rejected before bootstrap starts");
    assert!(matches!(
        err,
        revaer_config::ConfigError::InvalidField {
            field,
            value,
            reason,
            ..
        } if field == "http_port" && value.as_deref() == Some("0") && reason == "must be between 1 and 65535"
    ));
    postgres.close()?;
    Ok(())
}

#[tokio::test]
async fn run_app_with_database_url_surfaces_bind_failures_for_valid_persisted_config() -> Result<()>
{
    let _guard = bootstrap_test_guard().await;
    if std::env::var_os("REVAER_BOOTSTRAP_CHILD_BIND_CONFLICT").is_some() {
        let database_url =
            std::env::var("DATABASE_URL").expect("child bind-conflict test requires DATABASE_URL");
        let reserved_listener = TcpListener::bind(("127.0.0.1", 0))?;
        let reserved_port = i32::from(reserved_listener.local_addr()?.port());

        let service = ConfigService::new(database_url.clone()).await?;
        let mut app_profile = service.get_app_profile().await?;
        app_profile.immutable_keys.clear();
        app_profile.mode = AppMode::Setup;
        app_profile.bind_addr = IpAddr::from([127, 0, 0, 1]);
        app_profile.http_port = reserved_port;
        service
            .apply_changeset(
                "tester",
                "bootstrap-bind-conflict",
                SettingsChangeset {
                    app_profile: Some(app_profile),
                    ..SettingsChangeset::default()
                },
            )
            .await?;

        let err = timeout(
            BOOTSTRAP_BIND_FAILURE_TIMEOUT,
            run_app_with_database_url(database_url),
        )
        .await
        .expect("bootstrap should surface bind failure without serving")
        .expect_err("occupied socket should fail api server startup");
        assert!(matches!(err, AppError::ApiServer { .. }), "{err:?}");
        return Ok(());
    }

    // Exercise the runtime boundary with a sealed, least-privilege fixture.
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;

    let result = run_bootstrap_child(
        "run_app_with_database_url_surfaces_bind_failures_for_valid_persisted_config",
        &[
            ("DATABASE_URL", postgres.connection_string()),
            ("REVAER_TEST_DATABASE_URL", postgres.connection_string()),
            ("REVAER_BOOTSTRAP_CHILD_BIND_CONFLICT", "1"),
        ],
        &[],
    );
    postgres.close()?;
    result
}

#[tokio::test]
async fn run_app_with_database_url_rejects_out_of_range_http_port_changes_before_bootstrap()
-> Result<()> {
    let _guard = bootstrap_test_guard().await;
    // Exercise the runtime boundary with a sealed, least-privilege fixture.
    let mut postgres = start_postgres()?;
    postgres
        .initialize_runtime(include_str!("../../../revaer-data/init.sql"))
        .await?;

    let service = ConfigService::new(postgres.connection_string()).await?;
    let mut app_profile = service.get_app_profile().await?;
    app_profile.immutable_keys.clear();
    app_profile.mode = AppMode::Setup;
    app_profile.bind_addr = IpAddr::from([127, 0, 0, 1]);
    app_profile.http_port = 70_000;
    let err = service
        .apply_changeset(
            "tester",
            "bootstrap-out-of-range-port",
            SettingsChangeset {
                app_profile: Some(app_profile),
                ..SettingsChangeset::default()
            },
        )
        .await
        .expect_err("out of range http_port should be rejected before bootstrap starts");
    assert!(matches!(
        err,
        revaer_config::ConfigError::InvalidField {
            field,
            value,
            reason,
            ..
        } if field == "http_port" && value.as_deref() == Some("70000") && reason == "must be between 1 and 65535"
    ));
    postgres.close()?;
    Ok(())
}

#[tokio::test]
async fn manual_search_failure_stops_waiting_for_listener() -> Result<()> {
    let mut search = tokio::spawn(async {
        Err(revaer_data::DataError::QueryFailed {
            operation: "manual search claim",
            source: sqlx::Error::PoolClosed,
        })
    });
    let exit = super::await_listener_or_search(
        std::future::pending::<Result<(), revaer_api::ApiServerError>>(),
        &mut search,
    )
    .await;
    anyhow::ensure!(matches!(
        exit,
        super::ListenerExit::ManualSearch(Ok(Err(_)))
    ));
    Ok(())
}

#[tokio::test]
async fn listener_completion_retains_manual_search_owner_for_settlement() -> Result<()> {
    let (settle, settlement) = tokio::sync::oneshot::channel::<()>();
    let mut search = tokio::spawn(async {
        settlement
            .await
            .map_err(|source| revaer_data::DataError::BoundaryFailed {
                operation: "manual search settlement",
                source: Box::new(source),
            })?;
        Ok(())
    });
    let exit = super::await_listener_or_search(async { Ok(()) }, &mut search).await;
    anyhow::ensure!(matches!(exit, super::ListenerExit::Api(Ok(()))));
    anyhow::ensure!(
        !search.is_finished(),
        "The listener must not abort its transaction owner"
    );
    settle
        .send(())
        .map_err(|()| anyhow::anyhow!("Settlement owner was dropped"))?;
    search.await??;
    Ok(())
}
