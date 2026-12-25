use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use revaer_config::{ConfigService, SettingsFacade};
use revaer_data::baseline::PACKAGED_INIT_SHA256;
use revaer_data::provision::{PACKAGED_INIT, Provisioner, new_password};
use revaer_test_support::postgres::{AdminKind, FirstStartServer, ServerState};
use tempfile::TempDir;

use super::{DatabaseSettings, SavedLogin, State};
use crate::startup::{StartupError, startup_exit_code};

const PASSWORD_FILE: &str = "admin-password";

fn settings(server: &FirstStartServer, folder: &Path) -> Result<DatabaseSettings> {
    let file = folder.join(PASSWORD_FILE);
    std::fs::write(&file, format!("{}\n", server.admin_password()))?;
    Ok(DatabaseSettings {
        database_url: None,
        admin_url: Some(server.admin_url().to_owned()),
        admin_password_file: Some(file),
        ..without_admin(server, folder)
    })
}

fn without_admin(server: &FirstStartServer, folder: &Path) -> DatabaseSettings {
    DatabaseSettings {
        database_url: None,
        admin_url: None,
        admin_password_file: None,
        saved_login: saved_file(folder),
        database: server.database().to_owned(),
    }
}

fn saved_file(folder: &Path) -> PathBuf {
    folder.join("database.json")
}

fn finished(server: &FirstStartServer) -> ServerState {
    let owner = format!("{}_owner", server.database());
    let runtime = format!("{}_runtime", server.database());
    ServerState {
        logins: vec![
            (owner.clone(), false, false, false),
            (runtime, true, true, false),
        ],
        members: Vec::new(),
        database_owner: Some(owner),
        sealed: vec![PACKAGED_INIT_SHA256.to_vec()],
    }
}

fn refused(result: std::result::Result<String, StartupError>) -> Result<StartupError> {
    result.err().context("the start was accepted")
}

fn assert_saved(server: &FirstStartServer, folder: &Path, url: &str) -> Result<()> {
    let content = std::fs::read_to_string(saved_file(folder))?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&content)?,
        serde_json::json!({ "state": "ready", "url": url })
    );
    let admin = reqwest::Url::parse(server.admin_url())?;
    let kept = reqwest::Url::parse(url)?;
    assert_eq!(kept.username(), format!("{}_runtime", server.database()));
    assert_ne!(kept.username(), admin.username());
    assert!(!content.contains(server.admin_password()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(saved_file(folder))?.permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let mut names: Vec<_> = std::fs::read_dir(folder)?
        .map(|entry| Ok(entry?.file_name()))
        .collect::<std::io::Result<_>>()?;
    names.retain(|name| name != PASSWORD_FILE);
    assert_eq!(names, ["database.json"]);
    Ok(())
}

#[tokio::test]
async fn first_start_prepares_an_empty_server_and_the_second_needs_no_admin() -> Result<()> {
    for kind in [AdminKind::Superuser, AdminKind::Limited] {
        let server = FirstStartServer::start(kind).await?;
        let folder = TempDir::new()?;
        let url = settings(&server, folder.path())?.resolve().await?;
        assert_eq!(server.state().await?, finished(&server), "{kind:?}");
        assert_saved(&server, folder.path(), &url)?;

        std::fs::remove_file(folder.path().join(PASSWORD_FILE))?;
        let again = without_admin(&server, folder.path()).resolve().await?;
        assert_eq!(again, url);
        let service = ConfigService::new(again).await?;
        service.get_app_profile().await?;
        service.pool().close().await;
        assert_eq!(server.state().await?, finished(&server), "{kind:?}");
        server.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn an_interrupted_first_start_continues_with_the_saved_password() -> Result<()> {
    for completed in 0..=4 {
        let server = FirstStartServer::start(AdminKind::Limited).await?;
        let folder = TempDir::new()?;
        let password = new_password();
        let mut interrupted = Provisioner::connect(
            server.admin_url(),
            Some(server.admin_password()),
            server.database(),
        )
        .await?;
        interrupted.lock().await?;
        let pending = SavedLogin {
            state: State::Pending,
            url: interrupted.runtime_url(&password),
        };
        pending.write(&saved_file(folder.path()))?;
        if completed >= 1 {
            interrupted.create_roles(&password).await?;
        }
        if completed >= 2 {
            interrupted.create_database().await?;
        }
        if completed >= 3 {
            interrupted.load_schema(PACKAGED_INIT).await?;
        }
        if completed >= 4 {
            interrupted.disable_owner().await?;
        }
        drop(interrupted);

        let missing = refused(without_admin(&server, folder.path()).resolve().await)?;
        assert!(matches!(
            missing,
            StartupError::NoDatabase { interrupted: true }
        ));
        let url = settings(&server, folder.path())?.resolve().await?;
        assert_eq!(url, pending.url, "after {completed} steps");
        assert_eq!(
            server.state().await?,
            finished(&server),
            "after {completed} steps"
        );
        assert_saved(&server, folder.path(), &url)?;
        server.close().await?;
    }
    Ok(())
}

#[tokio::test]
async fn two_first_starts_at_once_share_one_result() -> Result<()> {
    let server = FirstStartServer::start(AdminKind::Limited).await?;
    let folder = TempDir::new()?;
    let (first, second) = tokio::join!(
        settings(&server, folder.path())?.resolve(),
        settings(&server, folder.path())?.resolve(),
    );
    let url = first?;
    assert_eq!(second?, url);
    assert_eq!(server.state().await?, finished(&server));
    assert_saved(&server, folder.path(), &url)?;
    server.close().await
}

#[tokio::test]
async fn a_server_that_is_not_empty_is_refused_and_left_alone() -> Result<()> {
    for database in [true, false] {
        let server = FirstStartServer::start(AdminKind::Limited).await?;
        let folder = TempDir::new()?;
        if database {
            server.occupy_database().await?;
        } else {
            server.occupy_login().await?;
        }
        let before = server.state().await?;
        let error = refused(settings(&server, folder.path())?.resolve().await)?.to_string();
        let existing = if database {
            format!("database {}", server.database())
        } else {
            format!("login {}_runtime", server.database())
        };
        assert!(error.contains(&existing), "{error}");
        assert_eq!(server.state().await?, before);
        assert!(!saved_file(folder.path()).exists());
        server.close().await?;
    }

    let server = FirstStartServer::start(AdminKind::Limited).await?;
    let folder = TempDir::new()?;
    let elsewhere = SavedLogin {
        state: State::Pending,
        url: format!(
            "postgres://{0}_runtime:saved-password@192.0.2.1:5432/{0}",
            server.database()
        ),
    };
    elsewhere.write(&saved_file(folder.path()))?;
    let error = refused(settings(&server, folder.path())?.resolve().await)?;
    assert!(
        error.to_string().contains("another database server"),
        "{error}"
    );
    assert_eq!(server.state().await?, ServerState::default());
    let kept = SavedLogin::read(&saved_file(folder.path()))?.context("the saved login is gone")?;
    assert_eq!(kept.url, elsewhere.url);
    server.close().await
}

/// The first printed line says `expected`, and nothing printed holds a secret or an address.
async fn assert_named(expected: &str, case: DatabaseSettings, secrets: &[&str]) -> Result<()> {
    let error = crate::AppError::from(refused(case.resolve().await)?);
    let details = format!("{error:?}");
    let mut printed = Vec::new();
    assert_eq!(
        startup_exit_code(Err(error), &mut printed),
        ExitCode::FAILURE
    );
    let printed = String::from_utf8(printed)?;
    assert!(
        printed.starts_with("Revaer could not start: ") && printed.contains(expected),
        "{expected}: {printed}"
    );
    for hidden in secrets.iter().chain(&["://"]) {
        assert!(
            !printed.contains(hidden) && !details.contains(hidden),
            "{expected}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn first_start_mistakes_are_named_without_secrets() -> Result<()> {
    const SECRET: &str = "do-not-print-this";
    let server = FirstStartServer::start(AdminKind::Limited).await?;
    let folder = TempDir::new()?;
    let file = folder.path().join(PASSWORD_FILE);
    let empty = folder.path().join("empty");
    std::fs::write(&empty, "\n")?;
    let damaged = folder.path().join("damaged.json");
    std::fs::write(&damaged, format!("{{\"state\":\"{SECRET}\"}}"))?;
    let mut unknown = reqwest::Url::parse(server.admin_url())?;
    unknown
        .set_username(&format!("{}_nobody", server.database()))
        .map_err(|()| anyhow::anyhow!("test database URL takes no login"))?;
    let hangs_up = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let silent = format!("postgres://admin@{}/postgres", hangs_up.local_addr()?);
    let hanging_up = tokio::spawn(async move { while hangs_up.accept().await.is_ok() {} });
    let address = server.admin_url().to_owned();

    let base = || without_admin(&server, folder.path());
    let given = |url: &str, password: &Path| DatabaseSettings {
        admin_url: Some(url.to_owned()),
        admin_password_file: Some(password.to_path_buf()),
        ..base()
    };
    let cases = [
        ("no database is set", base()),
        (
            "must name a file",
            DatabaseSettings {
                admin_url: Some(address.clone()),
                ..base()
            },
        ),
        ("must name a file", given(&address, &empty)),
        (
            "could not read",
            given(&address, &folder.path().join("absent")),
        ),
        (
            "must not contain a password",
            given(
                &format!("postgres://admin:{SECRET}@127.0.0.1/postgres"),
                &file,
            ),
        ),
        (
            "must not contain a password",
            given(
                &format!("postgres://127.0.0.1/postgres?password={SECRET}"),
                &file,
            ),
        ),
        (
            "address is not valid",
            given(
                &format!("postgres://admin@127.0.0.1:{SECRET}/postgres"),
                &file,
            ),
        ),
        ("did not answer the admin login", given(&silent, &file)),
        ("refused the admin login", given(unknown.as_str(), &file)),
        (
            "is damaged",
            DatabaseSettings {
                saved_login: damaged,
                ..given(&address, &file)
            },
        ),
        (
            "could not save the database login",
            DatabaseSettings {
                saved_login: folder.path().join("absent/database.json"),
                ..given(&address, &file)
            },
        ),
    ];
    for (expected, case) in cases {
        std::fs::write(&file, SECRET)?;
        if case.admin_url.as_deref() == Some(address.as_str()) {
            std::fs::write(&file, server.admin_password())?;
        }
        assert_named(expected, case, &[SECRET, server.admin_password()]).await?;
    }
    hanging_up.abort();
    assert_eq!(server.state().await?, ServerState::default());
    assert!(!saved_file(folder.path()).exists());
    server.close().await
}

#[tokio::test]
async fn a_given_database_url_wins_over_everything_else() -> Result<()> {
    let folder = TempDir::new()?;
    std::fs::write(saved_file(folder.path()), "damaged")?;
    let url = DatabaseSettings {
        database_url: Some("given".to_owned()),
        admin_url: Some("unused".to_owned()),
        admin_password_file: None,
        saved_login: saved_file(folder.path()),
        database: "unused".to_owned(),
    }
    .resolve()
    .await?;
    assert_eq!(url, "given");
    Ok(())
}
