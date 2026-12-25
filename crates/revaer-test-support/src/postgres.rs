//! Helpers for creating disposable databases on an externally managed Postgres instance.

use std::{
    cmp::Reverse,
    sync::atomic::{AtomicU64, Ordering},
    thread,
};

use anyhow::{Context, Result};
use revaer_data::provision::{Provisioner, new_password};
use sqlx::postgres::{PgConnectOptions, PgConnection, PgTransactionManager};
use sqlx::{AssertSqlSafe, ConnectOptions, Connection};
use sqlx_core::transaction::TransactionManager;
use url::{Position, Url, form_urlencoded};

async fn finish_fixture_transaction(
    mut transaction: sqlx::Transaction<'_, sqlx::Postgres>,
    result: std::result::Result<(), sqlx::Error>,
) -> Result<()> {
    let completed = match result {
        Ok(()) => PgTransactionManager::commit(transaction.as_mut()).await,
        Err(error) => Err(error),
    };
    match completed {
        Ok(()) => Ok(()),
        Err(original) => match PgTransactionManager::rollback(transaction.as_mut()).await {
            Ok(()) => Err(original.into()),
            Err(cleanup) => Err(anyhow::anyhow!(
                "{original}; fixture rollback failed: {cleanup}"
            )),
        },
    }
}

const TEST_DATABASE_URL_IS_REQUIRED: &str = "test database url is required";

#[doc = "Handle to a disposable Postgres database used in tests."]
#[rustfmt::skip]
pub struct TestDatabase { connection_string: String, admin_url: String, database: String, runtime_roles: bool, closed: bool }

impl std::fmt::Debug for TestDatabase {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TestDatabase")
            .field("database", &self.database)
            .field("runtime_roles", &self.runtime_roles)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl TestDatabase {
    /// Apply an evidence or fault-injection script to this initialized owned test database.
    ///
    /// The runtime login stays restricted. Only the fixture's retained
    /// administrative connection prepares synthetic evidence or deliberate corruption.
    ///
    /// # Errors
    /// Rejects closed or uninitialized fixtures and mismatched database identity;
    /// propagates script, transaction and connection failures.
    pub async fn apply_fixture_script(
        &self,
        script: &'static str,
        parameters: &[(&str, &str)],
    ) -> Result<()> {
        anyhow::ensure!(
            !self.closed && self.runtime_roles,
            "fixture is not initialized"
        );
        for (name, _) in parameters {
            anyhow::ensure!(
                name.starts_with("revaer_test."),
                "invalid fixture parameter"
            );
        }
        let mut connection = self.admin_connection().await?;
        let completed = async {
            let mut transaction = connection.begin().await?;
            let applied = async {
                for (name, value) in parameters {
                    sqlx::query("SELECT set_config($1, $2, true)")
                        .bind(name)
                        .bind(value)
                        .execute(&mut *transaction)
                        .await?;
                }
                sqlx::raw_sql(script).execute(&mut *transaction).await?;
                Ok::<(), sqlx::Error>(())
            }
            .await;
            finish_fixture_transaction(transaction, applied).await
        }
        .await;
        let closed = connection.close().await;
        match (completed, closed) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(original), Ok(())) => Err(original),
            (Ok(()), Err(cleanup)) => Err(cleanup.into()),
            (Err(original), Err(cleanup)) => Err(anyhow::anyhow!(
                "{original}; fixture connection close failed: {cleanup}"
            )),
        }
    }

    /// Connection options for administrative fixture-only SQL on this owned database.
    ///
    /// # Errors
    /// Rejects closed or uninitialized fixtures and invalid connection options.
    pub fn fixture_connect_options(&self) -> Result<PgConnectOptions> {
        anyhow::ensure!(
            !self.closed && self.runtime_roles,
            "fixture is not initialized"
        );
        let mut url = Url::parse(&self.admin_url)?;
        url.set_path(&self.database);
        Ok(url.as_str().parse()?)
    }

    /// Open a control connection to this owned initialized database for fixture setup.
    ///
    /// The application continues to use the restricted runtime login.
    ///
    /// # Errors
    /// Rejects closed or uninitialized fixtures and reports connection or identity failures.
    pub async fn admin_connection(&self) -> Result<PgConnection> {
        anyhow::ensure!(
            !self.closed && self.runtime_roles,
            "fixture is not initialized"
        );
        let mut connection = PgConnection::connect_with(&self.fixture_connect_options()?).await?;
        let identity = sqlx::query_scalar::<_, String>("SELECT current_database()")
            .fetch_one(&mut connection)
            .await;
        match identity {
            Ok(database) if database == self.database => Ok(connection),
            result => {
                let original = match result {
                    Ok(_) => anyhow::anyhow!("fixture reached another database"),
                    Err(error) => error.into(),
                };
                match connection.close().await {
                    Ok(()) => Err(original),
                    Err(cleanup) => Err(anyhow::anyhow!(
                        "{original}; fixture connection close failed: {cleanup}"
                    )),
                }
            }
        }
    }

    /// Count every setup code the server ever issued and still holds.
    ///
    /// # Errors
    /// Reports connection and query failures.
    pub async fn setup_code_count(&self) -> Result<i64> {
        let mut admin = self.admin_connection().await?;
        let count = sqlx::query_scalar("SELECT count(*) FROM public.setup_tokens")
            .fetch_one(&mut admin)
            .await?;
        admin.close().await?;
        Ok(count)
    }

    #[doc = "Connection string that can be passed to `sqlx` or other Postgres clients."]
    #[must_use]
    #[rustfmt::skip]
    pub fn connection_string(&self) -> &str { &self.connection_string }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            eprintln!("owned test database cleanup failed: {error}");
        }
    }
}

impl TestDatabase {
    /// Initialize and seal this owned database, then expose only its runtime login.
    ///
    /// Raw fixtures remain empty until this method is explicitly called. The
    /// logins, schema and seal come from the same code as a real first start.
    ///
    /// # Errors
    /// Returns initialization, sealing or connection errors. The handle retains
    /// cleanup ownership on failure; it must not be used as an initialized fixture.
    pub async fn initialize_runtime(&mut self, init: &str) -> Result<()> {
        anyhow::ensure!(
            !self.closed && !self.runtime_roles,
            "fixture is already initialized or closed"
        );
        anyhow::ensure!(
            !init.trim().is_empty(),
            "fixture initializer must not be empty"
        );
        let mut admin = PgConnection::connect(&self.connection_string).await?;
        let database: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&mut admin)
            .await?;
        anyhow::ensure!(
            database == self.database,
            "fixture connection reached another database"
        );
        // Retain role cleanup ownership even if commit reports an uncertain outcome.
        self.runtime_roles = true;
        let password = new_password();
        let mut server =
            Provisioner::connect(&self.connection_string, None, &self.database).await?;
        server.create_roles(&password).await?;
        // The fixture's database already exists, so it is handed over instead of created.
        let hand_over = format!(
            "ALTER DATABASE \"{0}\" OWNER TO \"{0}_owner\"",
            self.database
        );
        sqlx::raw_sql(AssertSqlSafe(hand_over))
            .execute(&mut admin)
            .await?;
        admin.close().await?;
        server.load_schema(init).await?;
        server.disable_owner().await?;
        let runtime_url = server.runtime_url(&password);
        server.close().await?;
        let mut runtime = PgConnection::connect(&runtime_url).await?;
        let identity: (String, String) = sqlx::query_as("SELECT current_database(), current_user")
            .fetch_one(&mut runtime)
            .await?;
        runtime.close().await?;
        anyhow::ensure!(
            identity == (self.database.clone(), format!("{}_runtime", self.database)),
            "fixture runtime connection has the wrong database or role"
        );
        self.connection_string = runtime_url;
        Ok(())
    }

    /// Remove the owned database and any fixture roles, reporting cleanup errors.
    ///
    /// # Errors
    /// Returns the administrative cleanup error. Drop also attempts cleanup on
    /// early returns, and reports failures rather than silently discarding them.
    pub fn close(mut self) -> Result<()> {
        self.cleanup()
    }

    fn cleanup(&mut self) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        run_admin_operation(
            &self.admin_url,
            &drop_database_sql(&self.database),
            "failed to drop test database",
        )?;
        if self.runtime_roles {
            let sql = format!(
                "DROP ROLE IF EXISTS \"{}_runtime\", \"{}_owner\"",
                self.database, self.database
            );
            run_admin_operation(&self.admin_url, &sql, "failed to drop test fixture roles")?;
        }
        self.closed = true;
        Ok(())
    }
}

#[doc = "Start a disposable test database on an externally managed Postgres instance."]
#[doc = ""]
#[doc = "# Errors"]
#[doc = "Returns an error when no test database URL is configured or provisioning fails."]
#[rustfmt::skip]
pub fn start_postgres() -> Result<TestDatabase> { std::env::var("REVAER_TEST_DATABASE_URL").ok().or_else(|| std::env::var("DATABASE_URL").ok()).context(TEST_DATABASE_URL_IS_REQUIRED).and_then(|url| start_postgres_at(&url)) }

#[doc = "Start a disposable test database using an explicit Postgres base URL."]
#[doc = ""]
#[doc = "# Errors"]
#[doc = "Returns an error when the URL is invalid or the database cannot be created and probed."]
#[doc = "Provisioning errors retain endpoint/admin attempt order with URL credentials redacted."]
pub fn start_postgres_at(base_url: &str) -> Result<TestDatabase> {
    let parsed = Url::parse(base_url).context("invalid postgres connection url")?;
    try_postgres_candidates(&parsed, create_test_database)
}

fn try_postgres_candidates<T>(
    parsed: &Url,
    mut create: impl FnMut(&Url) -> Result<T>,
) -> Result<T> {
    // Retain redacted rendered chains so Debug/source traversal cannot expose URL credentials.
    let mut failures = Vec::new();
    for (index, candidate) in postgres_url_candidates(parsed).iter().enumerate() {
        match create(candidate) {
            Ok(database) => return Ok(database),
            Err(error) => failures.push(format!(
                "endpoint attempt {} ({}): {}",
                index + 1,
                &candidate[Position::BeforeHost..Position::AfterPort],
                redact_url_credentials(&format!("{error:#}"), candidate),
            )),
        }
    }
    Err(anyhow::Error::msg(failures.join("; ")).context("failed to create database"))
}

fn create_test_database(parsed: &Url) -> Result<TestDatabase> {
    let database = unique_database_name();
    let connection_string = database_connection_string(parsed, &database);
    let create_sql = format!("CREATE DATABASE \"{database}\"");
    let admin_url =
        create_and_probe_database(parsed, &connection_string, &create_sql, run_admin_operation)?;
    Ok(TestDatabase {
        connection_string,
        admin_url,
        database,
        runtime_roles: false,
        closed: false,
    })
}

fn create_and_probe_database(
    parsed: &Url,
    connection_string: &str,
    create_sql: &str,
    mut run: impl FnMut(&str, &str, &'static str) -> Result<()>,
) -> Result<String> {
    let mut failures = Vec::new();
    for (index, admin_url) in admin_urls(parsed).into_iter().enumerate() {
        if let Err(error) = run(&admin_url, create_sql, "failed to issue CREATE DATABASE") {
            failures.push(format!("admin attempt {}: {error:#}", index + 1));
            continue;
        }
        if let Err(error) = run(
            connection_string,
            "SELECT 1",
            "failed to probe test database",
        ) {
            failures.push(format!("admin attempt {} probe: {error:#}", index + 1));
            break;
        }
        return Ok(admin_url);
    }
    Err(anyhow::Error::msg(failures.join("; ")))
}

fn redact_url_credentials(message: &str, url: &Url) -> String {
    let mut secrets = vec![url.as_str().to_owned(), url.username().to_owned()];
    secrets.extend(
        [url.password(), url.query(), url.fragment()]
            .into_iter()
            .flatten()
            .map(str::to_owned),
    );
    secrets.extend(
        url.query_pairs()
            .filter(|(key, _)| {
                matches!(
                    key.as_ref(),
                    "user" | "username" | "password" | "sslpassword" | "passfile" | "sslkey"
                )
            })
            .map(|(_, value)| value.into_owned()),
    );
    // Error messages can repeat decoded userinfo; preserve literal '+' and '&'
    // while using the existing form parser for percent decoding.
    let decoded: Vec<_> = secrets
        .iter()
        .flat_map(|secret| {
            let encoded = format!("value={}", secret.replace('+', "%2B").replace('&', "%26"));
            form_urlencoded::parse(encoded.as_bytes())
                .map(|(_, value)| value.into_owned())
                .collect::<Vec<_>>()
        })
        .collect();
    secrets.extend(decoded);
    secrets.sort_by_key(|secret| Reverse(secret.len()));
    secrets.dedup();
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(message.to_owned(), |message, secret| {
            message.replace(secret, "[redacted]")
        })
}

#[must_use]
#[rustfmt::skip]
fn unique_database_name() -> String { static NEXT_DATABASE_ID: AtomicU64 = AtomicU64::new(1); format!("revaer_test_{}_{}", std::process::id(), NEXT_DATABASE_ID.fetch_add(1, Ordering::Relaxed)) }

#[must_use]
#[rustfmt::skip]
fn drop_database_sql(database: &str) -> String { format!("DROP DATABASE IF EXISTS \"{database}\" WITH (FORCE)") }

#[rustfmt::skip]
fn database_connection_string(base_url: &Url, database: &str) -> String { let mut database_url = base_url.clone(); database_url.set_path(&format!("/{database}")); database_url.to_string() }

#[rustfmt::skip]
fn postgres_url_candidates(base_url: &Url) -> Vec<Url> { let mut candidates = vec![base_url.clone()]; if let Some(fallback) = local_docker_host_fallback(base_url) { candidates.push(fallback); } candidates }

#[rustfmt::skip]
fn local_docker_host_fallback(base_url: &Url) -> Option<Url> { match base_url.host_str()? { "localhost" | "127.0.0.1" => { let mut fallback = base_url.clone(); fallback.set_host(Some("host.docker.internal")).ok()?; Some(fallback) } _ => None } }

#[rustfmt::skip]
fn admin_urls(base_url: &Url) -> Vec<String> { let mut admin_url = base_url.clone(); admin_url.set_path("/postgres"); if admin_url.path() == base_url.path() { vec![admin_url.to_string()] } else { vec![admin_url.to_string(), base_url.to_string()] } }

#[rustfmt::skip]
fn run_admin_operation(connection_string: &str, sql: &str, error_context: &'static str) -> Result<()> { let connection_string = connection_string.to_owned(); let sql = sql.to_owned(); thread::spawn(move || { let runtime = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build().context("failed to build postgres admin runtime")?; runtime.block_on(async move { let mut connection = PgConnection::connect(&connection_string).await?; sqlx::query(AssertSqlSafe(sql)).execute(&mut connection).await.map(|_| ()).context(error_context) }) }).join().map_err(|_| anyhow::Error::msg("postgres admin worker panicked"))? }

/// Which kind of admin login the first start is given.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdminKind {
    /// The test server's own superuser.
    Superuser,
    /// A login that may only create databases and logins, as on hosted servers.
    Limited,
}

/// What the server holds under this fixture's names.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct ServerState {
    /// Name, login right, stored password, and any elevated right of each login.
    pub logins: Vec<(String, bool, bool, bool)>,
    /// Logins that can become, or act as, one of these logins.
    pub members: Vec<String>,
    /// Owner of the database, when it exists.
    pub database_owner: Option<String>,
    /// Digests of the sealed baselines in that database.
    pub sealed: Vec<Vec<u8>>,
}

/// Names reserved for one first start, removed when it is closed or dropped.
pub struct FirstStartServer {
    superuser: PgConnectOptions,
    admin_url: String,
    admin_password: String,
    database: String,
    closed: bool,
}

impl FirstStartServer {
    /// Reserve names on the configured test server and prepare the admin login.
    ///
    /// # Errors
    /// Fails without a test server or when the admin login can't be created.
    pub async fn start(kind: AdminKind) -> Result<Self> {
        static NEXT_FIRST_START: AtomicU64 = AtomicU64::new(1);
        let base = std::env::var("REVAER_TEST_DATABASE_URL")
            .or_else(|_| std::env::var("DATABASE_URL"))
            .context("test database url is required")?;
        let superuser: PgConnectOptions = base.parse()?;
        let database = format!(
            "revaer_first_{}_{}",
            std::process::id(),
            NEXT_FIRST_START.fetch_add(1, Ordering::Relaxed)
        );
        let mut admin_url = Url::parse(&base)?;
        let admin_password = match kind {
            AdminKind::Superuser => admin_url
                .password()
                .map_or_else(|| "unused-admin-password".to_owned(), str::to_owned),
            AdminKind::Limited => {
                let name = format!("{database}_admin");
                let password = "limited-admin-password";
                execute_as(
                    &superuser,
                    format!(
                        "CREATE ROLE \"{name}\" LOGIN CREATEDB CREATEROLE PASSWORD '{password}'"
                    ),
                )
                .await?;
                admin_url
                    .set_username(&name)
                    .map_err(|()| anyhow::anyhow!("test database URL takes no login"))?;
                password.to_owned()
            }
        };
        admin_url
            .set_password(None)
            .map_err(|()| anyhow::anyhow!("test database URL takes no password"))?;
        Ok(Self {
            superuser,
            admin_url: admin_url.to_string(),
            admin_password,
            database,
            closed: false,
        })
    }

    /// Address of the admin login, without its password.
    #[must_use]
    pub fn admin_url(&self) -> &str {
        &self.admin_url
    }

    /// Password of the admin login.
    #[must_use]
    pub fn admin_password(&self) -> &str {
        &self.admin_password
    }

    /// Name of the database that the first start creates.
    #[must_use]
    pub fn database(&self) -> &str {
        &self.database
    }

    /// Create the database as somebody else would have.
    ///
    /// # Errors
    /// Reports the server's failure.
    pub async fn occupy_database(&self) -> Result<()> {
        execute_as(
            &self.superuser,
            format!("CREATE DATABASE \"{}\"", self.database),
        )
        .await
    }

    /// Create the restricted login as somebody else would have.
    ///
    /// # Errors
    /// Reports the server's failure.
    pub async fn occupy_login(&self) -> Result<()> {
        execute_as(
            &self.superuser,
            format!("CREATE ROLE \"{}_runtime\"", self.database),
        )
        .await
    }

    /// Read everything the server holds under these names.
    ///
    /// # Errors
    /// Reports connection and query failures.
    pub async fn state(&self) -> Result<ServerState> {
        let names = vec![
            format!("{}_owner", self.database),
            format!("{}_runtime", self.database),
        ];
        let mut connection = PgConnection::connect_with(&self.superuser).await?;
        let logins = sqlx::query_as(
            "SELECT rolname::text, rolcanlogin, rolpassword IS NOT NULL,
                    rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls
             FROM pg_authid WHERE rolname = ANY($1) ORDER BY rolname",
        )
        .bind(&names)
        .fetch_all(&mut connection)
        .await?;
        // A limited admin always keeps the right to manage the logins it made.
        // Only being able to become them, or having their rights, counts here.
        let members = sqlx::query_scalar(
            "SELECT member::regrole::text FROM pg_auth_members
             WHERE roleid IN (SELECT oid FROM pg_authid WHERE rolname = ANY($1))
               AND (set_option OR inherit_option)",
        )
        .bind(&names)
        .fetch_all(&mut connection)
        .await;
        let database_owner = sqlx::query_scalar(
            "SELECT pg_get_userbyid(datdba)::text FROM pg_database WHERE datname = $1",
        )
        .bind(&self.database)
        .fetch_optional(&mut connection)
        .await?;
        connection.close().await?;
        let mut sealed = Vec::new();
        if database_owner.is_some() {
            let options = self.superuser.clone().database(&self.database);
            let mut connection = PgConnection::connect_with(&options).await?;
            let loaded: bool = sqlx::query_scalar(
                "SELECT to_regclass('revaer_system.database_baseline') IS NOT NULL",
            )
            .fetch_one(&mut connection)
            .await?;
            if loaded {
                sealed =
                    sqlx::query_scalar("SELECT init_sha256 FROM revaer_system.database_baseline")
                        .fetch_all(&mut connection)
                        .await?;
            }
            connection.close().await?;
        }
        Ok(ServerState {
            logins,
            members: members?,
            database_owner,
            sealed,
        })
    }

    /// Remove everything under these names.
    ///
    /// # Errors
    /// Reports the server's failure.
    pub async fn close(mut self) -> Result<()> {
        self.closed = true;
        remove_first_start(&self.superuser, &self.database).await
    }
}

impl Drop for FirstStartServer {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let options = self.superuser.clone();
        let database = self.database.clone();
        let removed = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(remove_first_start(&options, &database))
        })
        .join();
        if !matches!(removed, Ok(Ok(()))) {
            eprintln!("first-start fixture cleanup failed");
        }
    }
}

async fn remove_first_start(superuser: &PgConnectOptions, database: &str) -> Result<()> {
    execute_as(
        superuser,
        format!("DROP DATABASE IF EXISTS \"{database}\" WITH (FORCE)"),
    )
    .await?;
    execute_as(
        superuser,
        format!(
            "DROP ROLE IF EXISTS \"{database}_runtime\", \"{database}_owner\", \"{database}_admin\""
        ),
    )
    .await
}

async fn execute_as(options: &PgConnectOptions, statement: String) -> Result<()> {
    let mut connection = options.connect().await?;
    sqlx::raw_sql(AssertSqlSafe(statement))
        .execute(&mut connection)
        .await?;
    connection.close().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provision_with(
        parsed: &Url,
        mut run: impl FnMut(&str, &str, &'static str) -> Result<()>,
    ) -> Result<String> {
        try_postgres_candidates(parsed, |candidate| {
            create_and_probe_database(
                candidate,
                &database_connection_string(candidate, "revaer_test_fixture"),
                "CREATE DATABASE \"revaer_test_fixture\"",
                &mut run,
            )
        })
    }

    #[test]
    fn provisioning_preserves_endpoint_and_admin_failures_in_order() -> Result<()> {
        let base_url = Url::parse("postgres://127.0.0.1:55432/revaer")?;
        let mut attempts = Vec::new();
        let result = provision_with(&base_url, |url, sql, context| {
            attempts.push(url.to_owned());
            assert_eq!(sql, "CREATE DATABASE \"revaer_test_fixture\"");
            Err(anyhow::Error::msg(format!("failure {}", attempts.len())).context(context))
        });
        let Err(error) = result else {
            anyhow::bail!("provisioning should fail");
        };

        assert_eq!(
            attempts,
            [
                "postgres://127.0.0.1:55432/postgres",
                "postgres://127.0.0.1:55432/revaer",
                "postgres://host.docker.internal:55432/postgres",
                "postgres://host.docker.internal:55432/revaer",
            ]
        );
        assert_eq!(
            format!("{error:#}"),
            concat!(
                "failed to create database: ",
                "endpoint attempt 1 (127.0.0.1:55432): ",
                "admin attempt 1: failed to issue CREATE DATABASE: failure 1; ",
                "admin attempt 2: failed to issue CREATE DATABASE: failure 2; ",
                "endpoint attempt 2 (host.docker.internal:55432): ",
                "admin attempt 1: failed to issue CREATE DATABASE: failure 3; ",
                "admin attempt 2: failed to issue CREATE DATABASE: failure 4",
            )
        );
        Ok(())
    }

    #[test]
    fn provisioning_stops_after_primary_or_later_admin_success() -> Result<()> {
        let base_url = Url::parse("postgres://127.0.0.1:55432/revaer?sslmode=disable")?;
        for successful_admin in [1, 2] {
            let mut attempts = Vec::new();
            let admin_url = provision_with(&base_url, |url, sql, context| {
                attempts.push(url.to_owned());
                if attempts.len() < successful_admin {
                    anyhow::bail!("first admin refused");
                }
                if attempts.len() == successful_admin {
                    assert_eq!(sql, "CREATE DATABASE \"revaer_test_fixture\"");
                    assert_eq!(context, "failed to issue CREATE DATABASE");
                } else {
                    assert_eq!(sql, "SELECT 1");
                    assert_eq!(context, "failed to probe test database");
                }
                Ok(())
            })?;

            let mut expected = admin_urls(&base_url);
            expected.truncate(successful_admin);
            assert_eq!(Some(&admin_url), expected.last());
            expected.push(database_connection_string(&base_url, "revaer_test_fixture"));
            assert_eq!(attempts, expected);
        }
        Ok(())
    }

    #[test]
    fn provisioning_returns_fallback_success_without_extra_attempts() -> Result<()> {
        let base_url = Url::parse("postgres://127.0.0.1:55432/revaer")?;
        for fail_probe in [false, true] {
            let mut attempts = Vec::new();
            let admin_url = provision_with(&base_url, |url, sql, _| {
                attempts.push(url.to_owned());
                let parsed = Url::parse(url)?;
                if parsed.host_str() == Some("127.0.0.1") && (!fail_probe || sql == "SELECT 1") {
                    anyhow::bail!("primary failed");
                }
                Ok(())
            })?;

            assert_eq!(admin_url, "postgres://host.docker.internal:55432/postgres");
            assert_eq!(
                attempts,
                [
                    "postgres://127.0.0.1:55432/postgres",
                    if fail_probe {
                        "postgres://127.0.0.1:55432/revaer_test_fixture"
                    } else {
                        "postgres://127.0.0.1:55432/revaer"
                    },
                    "postgres://host.docker.internal:55432/postgres",
                    "postgres://host.docker.internal:55432/revaer_test_fixture",
                ]
            );
        }
        Ok(())
    }

    #[test]
    fn probe_failure_keeps_the_preceding_admin_failure() -> Result<()> {
        let base_url = Url::parse("postgres://db.example.test:55432/revaer")?;
        let mut attempts = Vec::new();
        let result = provision_with(&base_url, |url, sql, context| {
            attempts.push(url.to_owned());
            if attempts.len() == 1 {
                anyhow::bail!("first admin refused");
            }
            if sql == "SELECT 1" {
                return Err(anyhow::Error::msg("probe refused").context(context));
            }
            Ok(())
        });
        let Err(error) = result else {
            anyhow::bail!("probe should fail");
        };

        assert_eq!(
            attempts,
            [
                "postgres://db.example.test:55432/postgres",
                "postgres://db.example.test:55432/revaer",
                "postgres://db.example.test:55432/revaer_test_fixture",
            ]
        );
        assert_eq!(
            format!("{error:#}"),
            concat!(
                "failed to create database: endpoint attempt 1 (db.example.test:55432): ",
                "admin attempt 1: first admin refused; ",
                "admin attempt 2 probe: failed to probe test database: probe refused",
            )
        );
        Ok(())
    }

    #[test]
    fn provisioning_keeps_single_remote_postgres_admin_attempt() -> Result<()> {
        let base_url = Url::parse("postgres://db.example.test:55432/postgres")?;
        let mut attempts = Vec::new();
        let result = provision_with(&base_url, |url, _, _| {
            attempts.push(url.to_owned());
            anyhow::bail!("only attempt refused");
        });
        let Err(error) = result else {
            anyhow::bail!("provisioning should fail");
        };

        assert_eq!(attempts, [base_url.as_str()]);
        assert_eq!(
            format!("{error:#}"),
            concat!(
                "failed to create database: endpoint attempt 1 (db.example.test:55432): ",
                "admin attempt 1: only attempt refused",
            )
        );
        Ok(())
    }

    #[test]
    fn provisioning_failure_context_redacts_credentials_and_url_extras() -> Result<()> {
        let mut base_url = Url::parse("postgres://127.0.0.1:55432/revaer")?;
        let username = format!("{}+&@role", unique_database_name());
        let password = format!("{}+&@password", unique_database_name());
        let query_password = format!("{}+&@query", unique_database_name());
        let fragment = unique_database_name();
        base_url
            .set_username(&username)
            .map_err(|()| anyhow::anyhow!("failed to set fixture username"))?;
        base_url
            .set_password(Some(&password))
            .map_err(|()| anyhow::anyhow!("failed to set fixture password"))?;
        base_url
            .query_pairs_mut()
            .append_pair("password", &query_password)
            .append_pair("sslmode", "disable");
        base_url.set_fragment(Some(&fragment));
        let result = provision_with(&base_url, |url, _, context| {
            Err(anyhow::anyhow!(
                "login refused for {username} with {password}; \
                 query credential {query_password}; connection {url}"
            )
            .context(context))
        });
        let Err(error) = result else {
            anyhow::bail!("provisioning should fail");
        };

        let secrets = [
            username.as_str(),
            password.as_str(),
            query_password.as_str(),
            fragment.as_str(),
            base_url.username(),
            base_url.password().context("fixture password missing")?,
            base_url.query().context("fixture query missing")?,
        ];
        for rendered in [
            format!("{error:#}"),
            format!("{error:?}"),
            format!("{error:#?}"),
        ] {
            for secret in secrets {
                assert!(!rendered.contains(secret));
            }
            assert!(rendered.contains("login refused"));
            assert!(rendered.contains("[redacted]"));
            assert!(rendered.contains("endpoint attempt 1 (127.0.0.1:55432)"));
            assert!(rendered.contains("endpoint attempt 2 (host.docker.internal:55432)"));
        }
        for source in error.chain() {
            for secret in secrets {
                assert!(!source.to_string().contains(secret));
            }
        }
        Ok(())
    }

    #[test]
    fn database_connection_string_replaces_database_name() {
        let base_url =
            Url::parse("postgres://localhost:5432/postgres").expect("valid postgres url");

        let connection_string = database_connection_string(&base_url, "revaer_test_fixture");

        assert_eq!(
            connection_string,
            "postgres://localhost:5432/revaer_test_fixture"
        );
    }

    #[test]
    fn admin_urls_include_base_when_database_is_not_postgres() {
        let base_url = Url::parse("postgres://localhost:5432/revaer").expect("valid url");

        let admin_urls = admin_urls(&base_url);

        assert_eq!(
            admin_urls,
            vec![
                "postgres://localhost:5432/postgres".to_string(),
                "postgres://localhost:5432/revaer".to_string()
            ]
        );
    }

    #[test]
    fn admin_urls_deduplicate_postgres_database() {
        let base_url = Url::parse("postgres://localhost:5432/postgres").expect("valid url");

        let admin_urls = admin_urls(&base_url);

        assert_eq!(
            admin_urls,
            vec!["postgres://localhost:5432/postgres".to_string()]
        );
    }

    #[test]
    fn local_docker_host_fallback_rewrites_localhost_only() {
        let password = std::process::id();
        let local = Url::parse(&format!(
            "postgres://user:{password}@localhost:55432/postgres"
        ))
        .expect("valid postgres url");
        let remote = Url::parse(&format!(
            "postgres://user:{password}@db.example.test:5432/postgres"
        ))
        .expect("valid postgres url");

        assert_eq!(
            local_docker_host_fallback(&local).map(|url| url.to_string()),
            Some(format!(
                "postgres://user:{password}@host.docker.internal:55432/postgres"
            ))
        );
        assert!(local_docker_host_fallback(&remote).is_none());
    }

    #[test]
    fn drop_database_sql_forces_stale_pool_sessions_closed() {
        assert_eq!(
            drop_database_sql("revaer_test_42_7"),
            "DROP DATABASE IF EXISTS \"revaer_test_42_7\" WITH (FORCE)"
        );
    }
}
