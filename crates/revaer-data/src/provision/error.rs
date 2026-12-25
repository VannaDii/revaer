use std::error::Error;
use std::fmt::{self, Display, Formatter};

use crate::DataError;
use crate::baseline::BaselineReadError;

/// The login a connection was made with.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Login {
    /// The login the operator handed over.
    Admin,
    /// The login that owns the schema.
    Owner,
    /// The restricted login Revaer keeps.
    Runtime,
}

impl Display for Login {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Admin => "admin login",
            Self::Owner => "schema owner login",
            Self::Runtime => "restricted login",
        })
    }
}

/// One part of the first start, named in failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    /// Waiting for another first start.
    Lock,
    /// Looking at what the server already holds.
    Inspect,
    /// Creating the two logins.
    CreateLogins,
    /// Creating the database.
    CreateDatabase,
    /// Loading and sealing the schema.
    LoadSchema,
    /// Disabling the owner login.
    DisableOwner,
    /// Checking the result as the restricted login.
    Verify,
    /// Closing a connection.
    Close,
}

impl Display for Step {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Lock => "waiting for another first start",
            Self::Inspect => "looking at the server",
            Self::CreateLogins => "creating the logins",
            Self::CreateDatabase => "creating the database",
            Self::LoadSchema => "loading the schema",
            Self::DisableOwner => "disabling the schema owner login",
            Self::Verify => "checking the new database",
            Self::Close => "closing the database connection",
        })
    }
}

/// A first-start failure without any password or address.
#[derive(Debug, Eq, PartialEq)]
pub enum ProvisionError {
    /// The admin address could not be read. It is not repeated.
    InvalidAddress,
    /// The server did not answer.
    Unreachable {
        /// Login used for the connection.
        login: Login,
    },
    /// The server answered and refused the connection.
    Refused {
        /// Login used for the connection.
        login: Login,
        /// SQLSTATE from the server.
        sqlstate: String,
    },
    /// The server is older than `PostgreSQL` 18.
    UnsupportedServer {
        /// Names the version found and the version needed.
        source: BaselineReadError,
    },
    /// The server already holds something this first start would create.
    AlreadyExists {
        /// Kind and name of the existing object.
        existing: String,
    },
    /// A saved, unfinished first start belongs to another server.
    OtherServer,
    /// A step did not finish in time.
    TimedOut {
        /// Unfinished step.
        step: Step,
    },
    /// The server or the connection failed during a step.
    Failed {
        /// Failed step.
        step: Step,
        /// SQLSTATE, when the server supplied one.
        sqlstate: Option<String>,
        /// The server's own words, kept only for the packaged schema, which holds no secrets.
        message: Option<String>,
    },
    /// The new database does not match the packaged schema.
    Baseline {
        /// Credential-free baseline failure.
        source: BaselineReadError,
    },
}

impl ProvisionError {
    pub(super) fn connect(login: Login, error: &sqlx::Error) -> Self {
        match error
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
        {
            Some(code) => Self::Refused {
                login,
                sqlstate: code.into_owned(),
            },
            None => Self::Unreachable { login },
        }
    }

    pub(super) fn step(step: Step, error: &DataError) -> Self {
        Self::Failed {
            step,
            sqlstate: error.database_code(),
            message: None,
        }
    }

    pub(super) fn schema(error: &DataError) -> Self {
        let original = match error {
            DataError::RollbackFailed { original, .. } => original,
            other => other,
        };
        let message = match original {
            DataError::QueryFailed {
                source: sqlx::Error::Database(database),
                ..
            } => {
                let hint = database
                    .try_downcast_ref::<sqlx::postgres::PgDatabaseError>()
                    .and_then(sqlx::postgres::PgDatabaseError::hint);
                Some(hint.unwrap_or(database.message()).to_owned())
            }
            _ => None,
        };
        Self::Failed {
            step: Step::LoadSchema,
            sqlstate: error.database_code(),
            message,
        }
    }
}

impl Display for ProvisionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAddress => formatter.write_str("the admin database address is not valid"),
            Self::Unreachable { login } => write!(
                formatter,
                "the database server did not answer the {login}; check that it is running and that the address is right"
            ),
            Self::Refused { login, sqlstate } => write!(
                formatter,
                "the database server refused the {login} (SQLSTATE {sqlstate})"
            ),
            Self::UnsupportedServer { source } | Self::Baseline { source } => {
                source.fmt(formatter)
            }
            Self::AlreadyExists { existing } => write!(
                formatter,
                "the server already has the {existing}, and this Revaer has no saved login for it; nothing was changed"
            ),
            Self::OtherServer => formatter.write_str(
                "an unfinished first start was saved for another database server; nothing was changed",
            ),
            Self::TimedOut { step } => write!(formatter, "{step} took too long"),
            Self::Failed {
                step,
                sqlstate,
                message,
            } => {
                write!(formatter, "{step} failed")?;
                if let Some(sqlstate) = sqlstate {
                    write!(formatter, " (SQLSTATE {sqlstate})")?;
                }
                if let Some(message) = message {
                    write!(formatter, ": {message}")?;
                }
                Ok(())
            }
        }
    }
}

impl Error for ProvisionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::UnsupportedServer { source } | Self::Baseline { source } => Some(source),
            _ => None,
        }
    }
}
