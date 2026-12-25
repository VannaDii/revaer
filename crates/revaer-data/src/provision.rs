//! Create Revaer's logins, database and schema on an empty server.
//!
//! The steps run in the order of the methods on [`Provisioner`], and each one can
//! run again after an interruption. Nothing is ever dropped. The admin login is
//! used here and never stored.
//!
//! Failures keep the step and SQLSTATE but not the driver's error: the server can
//! repeat a failed statement, and with it the new password.

mod error;

use std::future::Future;
use std::str::FromStr;
use std::time::Duration;

use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgConnection};
use tokio::time::timeout;
use uuid::Uuid;

pub use error::{Login, ProvisionError, Step};

use crate::baseline::{PACKAGED_INIT_SHA256, read_runtime_baseline, require_supported_server};
use crate::transaction::{begin_transaction, finish_transaction};

/// The exact schema whose digest is [`PACKAGED_INIT_SHA256`].
pub const PACKAGED_INIT: &str = include_str!("../init.sql");

const CONNECT_BOUND: Duration = Duration::from_secs(10);
const STATEMENT_BOUND: Duration = Duration::from_secs(30);
const LOCK_BOUND: Duration = Duration::from_mins(3);
const SCHEMA_BOUND: Duration = Duration::from_mins(3);

const CREATE_ROLES: &str = include_str!("provision/roles.sql");
const GRANT_OWNER: &str = include_str!("provision/grant-owner.sql");
const DISABLE_OWNER: &str = include_str!("provision/disable-owner.sql");

/// An open admin connection that prepares one named database.
pub struct Provisioner {
    admin: PgConnection,
    options: PgConnectOptions,
    database: String,
    owner_password: String,
}

impl Provisioner {
    /// Connect with the admin login. `password` overrides one in the address.
    ///
    /// # Errors
    ///
    /// Fails when the address is malformed or the server refuses the login.
    pub async fn connect(
        admin_url: &str,
        password: Option<&str>,
        database: &str,
    ) -> Result<Self, ProvisionError> {
        let mut options =
            PgConnectOptions::from_str(admin_url).map_err(|_| ProvisionError::InvalidAddress)?;
        if let Some(password) = password {
            options = options.password(password);
        }
        Ok(Self {
            admin: connect(&options, Login::Admin).await?,
            options,
            database: database.to_owned(),
            owner_password: new_password(),
        })
    }

    /// Check the server before anything is created on it.
    ///
    /// # Errors
    ///
    /// Fails when the server is older than `PostgreSQL` 18.
    pub fn require_supported_server(&self) -> Result<(), ProvisionError> {
        require_supported_server(self.admin.server_version_num())
            .map_err(|source| ProvisionError::UnsupportedServer { source })
    }

    /// Wait for any other first start of this database, then hold the lock until close.
    ///
    /// # Errors
    ///
    /// Fails when another first start does not finish in time.
    pub async fn lock(&mut self) -> Result<(), ProvisionError> {
        let query = sqlx::query(
            "SELECT pg_advisory_lock(hashtextextended('revaer first start ' || $1, 0))",
        )
        .bind(&self.database);
        bounded(Step::Lock, LOCK_BOUND, query.execute(&mut self.admin)).await?;
        Ok(())
    }

    /// Refuse a server that already holds the database or either login.
    ///
    /// # Errors
    ///
    /// Fails and names what already exists.
    pub async fn require_unclaimed(&mut self) -> Result<(), ProvisionError> {
        let query = sqlx::query_scalar::<_, String>(
            "SELECT format('database %I', datname) FROM pg_catalog.pg_database WHERE datname = $1
             UNION ALL
             SELECT format('login %I', rolname) FROM pg_catalog.pg_roles WHERE rolname IN ($2, $3)
             LIMIT 1",
        )
        .bind(&self.database)
        .bind(self.owner())
        .bind(self.runtime());
        match bounded(
            Step::Inspect,
            STATEMENT_BOUND,
            query.fetch_optional(&mut self.admin),
        )
        .await?
        {
            Some(existing) => Err(ProvisionError::AlreadyExists { existing }),
            None => Ok(()),
        }
    }

    /// Take the password out of a saved runtime address for this same server.
    ///
    /// # Errors
    ///
    /// Fails when the saved address belongs to another server or database.
    pub fn resume_password(&self, saved_url: &str) -> Result<String, ProvisionError> {
        let saved =
            PgConnectOptions::from_str(saved_url).map_err(|_| ProvisionError::OtherServer)?;
        let password = saved.to_url_lossy().password().map(str::to_owned);
        match password {
            Some(password)
                if saved.get_host() == self.options.get_host()
                    && saved.get_port() == self.options.get_port()
                    && saved.get_socket() == self.options.get_socket()
                    && saved.get_database() == Some(self.database.as_str()) =>
            {
                Ok(password)
            }
            _ => Err(ProvisionError::OtherServer),
        }
    }

    /// The address of the restricted login. It contains the password.
    #[must_use]
    pub fn runtime_url(&self, password: &str) -> String {
        self.login_options(&self.runtime(), password)
            .to_url_lossy()
            .to_string()
    }

    /// Create both logins, or give existing ones the current passwords.
    ///
    /// # Errors
    ///
    /// Fails when the admin login may not create logins.
    pub async fn create_roles(&mut self, runtime_password: &str) -> Result<(), ProvisionError> {
        let settings = [
            ("revaer_provision.owner", self.owner()),
            ("revaer_provision.runtime", self.runtime()),
            (
                "revaer_provision.owner_password",
                self.owner_password.clone(),
            ),
            (
                "revaer_provision.runtime_password",
                runtime_password.to_owned(),
            ),
        ];
        self.run_script(Step::CreateLogins, CREATE_ROLES, &settings)
            .await
    }

    /// Create the database for the owner login, unless an earlier attempt did.
    ///
    /// # Errors
    ///
    /// Fails when the admin login may not create databases, or when a database
    /// of this name belongs to another login.
    pub async fn create_database(&mut self) -> Result<(), ProvisionError> {
        let query = sqlx::query_scalar::<_, String>(
            "SELECT pg_catalog.pg_get_userbyid(datdba)::text FROM pg_catalog.pg_database WHERE datname = $1",
        )
        .bind(&self.database);
        let owner = bounded(
            Step::Inspect,
            STATEMENT_BOUND,
            query.fetch_optional(&mut self.admin),
        )
        .await?;
        if let Some(owner) = owner {
            return if owner == self.owner() {
                Ok(())
            } else {
                Err(ProvisionError::AlreadyExists {
                    existing: format!("database {}", self.database),
                })
            };
        }
        let settings = [("revaer_provision.owner", self.owner())];
        self.run_script(Step::CreateDatabase, GRANT_OWNER, &settings)
            .await?;
        // CREATE DATABASE takes no parameters and no transaction; the server quotes the names.
        let query = sqlx::query_scalar::<_, String>(
            "SELECT format('CREATE DATABASE %I OWNER %I TEMPLATE template0', $1::text, $2::text)",
        )
        .bind(&self.database)
        .bind(self.owner());
        let statement = bounded(
            Step::CreateDatabase,
            STATEMENT_BOUND,
            query.fetch_one(&mut self.admin),
        )
        .await?;
        bounded(
            Step::CreateDatabase,
            STATEMENT_BOUND,
            sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut self.admin),
        )
        .await?;
        Ok(())
    }

    /// Load and seal the schema as the owner login, in one transaction.
    ///
    /// An earlier attempt either sealed all of it or left nothing behind, so an
    /// existing schema is kept and judged by [`Self::verify_runtime`].
    ///
    /// # Errors
    ///
    /// Fails when the owner login can't connect or the server rejects the schema.
    pub async fn load_schema(&mut self, init: &str) -> Result<(), ProvisionError> {
        let options = self.login_options(&self.owner(), &self.owner_password);
        let mut owner = connect(&options, Login::Owner).await?;
        let query =
            sqlx::query_scalar::<_, bool>("SELECT to_regnamespace('revaer_system') IS NOT NULL");
        let present = bounded(Step::Inspect, STATEMENT_BOUND, query.fetch_one(&mut owner)).await?;
        if !present {
            timeout(
                SCHEMA_BOUND,
                load_and_seal(&mut owner, init, &self.runtime()),
            )
            .await
            .map_err(|_| ProvisionError::TimedOut {
                step: Step::LoadSchema,
            })?
            .map_err(|error| ProvisionError::schema(&error))?;
        }
        close(owner).await
    }

    /// Take the login, its password and any admin membership away from the owner.
    ///
    /// # Errors
    ///
    /// Fails when the admin login may not change the owner login.
    pub async fn disable_owner(&mut self) -> Result<(), ProvisionError> {
        let settings = [("revaer_provision.owner", self.owner())];
        self.run_script(Step::DisableOwner, DISABLE_OWNER, &settings)
            .await
    }

    /// Connect with the restricted login and check the sealed baseline.
    ///
    /// # Errors
    ///
    /// Fails when the login can't connect or the schema is not the packaged one.
    pub async fn verify_runtime(&self, password: &str) -> Result<(), ProvisionError> {
        let runtime = self.runtime();
        let mut connection =
            connect(&self.login_options(&runtime, password), Login::Runtime).await?;
        timeout(
            STATEMENT_BOUND,
            read_runtime_baseline(&mut connection, PACKAGED_INIT_SHA256, &runtime),
        )
        .await
        .map_err(|_| ProvisionError::TimedOut { step: Step::Verify })?
        .map_err(|source| ProvisionError::Baseline { source })?;
        close(connection).await
    }

    /// Close the admin connection, which also releases the lock.
    ///
    /// # Errors
    ///
    /// Fails when the connection does not close cleanly.
    pub async fn close(self) -> Result<(), ProvisionError> {
        close(self.admin).await
    }

    fn owner(&self) -> String {
        format!("{}_owner", self.database)
    }

    fn runtime(&self) -> String {
        format!("{}_runtime", self.database)
    }

    fn login_options(&self, login: &str, password: &str) -> PgConnectOptions {
        self.options
            .clone()
            .username(login)
            .password(password)
            .database(&self.database)
    }

    /// Run a fixed script whose values reach the server as bound settings.
    async fn run_script(
        &mut self,
        step: Step,
        script: &'static str,
        settings: &[(&str, String)],
    ) -> Result<(), ProvisionError> {
        let run = async {
            let mut transaction = begin_transaction(&mut self.admin).await?;
            let result = async {
                for (name, value) in settings {
                    sqlx::query("SELECT set_config($1, $2, true)")
                        .bind(*name)
                        .bind(value)
                        .execute(&mut *transaction)
                        .await?;
                }
                sqlx::raw_sql(script).execute(&mut *transaction).await?;
                Ok(())
            }
            .await;
            finish_transaction(transaction, result).await
        };
        timeout(STATEMENT_BOUND, run)
            .await
            .map_err(|_| ProvisionError::TimedOut { step })?
            .map_err(|error| ProvisionError::step(step, &error))
    }
}

/// Make a password with 244 random bits that needs no escaping in an address.
#[must_use]
pub fn new_password() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

async fn load_and_seal(
    owner: &mut PgConnection,
    init: &str,
    runtime: &str,
) -> crate::DataResult<()> {
    let mut transaction = begin_transaction(owner).await?;
    let result = async {
        sqlx::raw_sql(AssertSqlSafe(init))
            .execute(&mut *transaction)
            .await?;
        sqlx::query("SELECT * FROM revaer_system.seal_database_baseline_v1(1::smallint, sha256(convert_to($1, 'UTF8')), $2)")
            .bind(init)
            .bind(runtime)
            .execute(&mut *transaction)
            .await?;
        Ok(())
    }
    .await;
    finish_transaction(transaction, result).await
}

async fn connect(options: &PgConnectOptions, login: Login) -> Result<PgConnection, ProvisionError> {
    timeout(CONNECT_BOUND, PgConnection::connect_with(options))
        .await
        .map_err(|_| ProvisionError::Unreachable { login })?
        .map_err(|error| ProvisionError::connect(login, &error))
}

async fn close(connection: PgConnection) -> Result<(), ProvisionError> {
    bounded(Step::Close, CONNECT_BOUND, connection.close()).await
}

async fn bounded<T>(
    step: Step,
    bound: Duration,
    work: impl Future<Output = sqlx::Result<T>>,
) -> Result<T, ProvisionError> {
    timeout(bound, work)
        .await
        .map_err(|_| ProvisionError::TimedOut { step })?
        .map_err(|error| ProvisionError::step(step, &error.into()))
}
