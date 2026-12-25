//! What the operator sees when a run ends before logging begins.

use std::error::Error;
use std::io::Write;
use std::path::PathBuf;
use std::process::{ExitCode, Termination};

use revaer_data::baseline::BaselineReadError;
use revaer_data::provision::ProvisionError;
use thiserror::Error;

use crate::{AppError, AppResult};

/// A startup setting or first start that the operator has to put right.
///
/// The messages are printed as they are, so none may contain a password or an address.
#[derive(Debug, Error)]
pub enum StartupError {
    /// No login was given or saved.
    #[error("{}", no_database(*interrupted))]
    NoDatabase {
        /// A first start began here and did not finish.
        interrupted: bool,
    },
    /// The admin address contains a password.
    #[error(
        "REVAER_DATABASE_ADMIN_URL must not contain a password; put it in the file that REVAER_DATABASE_ADMIN_PASSWORD_FILE names"
    )]
    PasswordInAdminAddress,
    /// The admin password file is not named, or is empty.
    #[error(
        "the first start needs the admin password: REVAER_DATABASE_ADMIN_PASSWORD_FILE must name a file that contains it"
    )]
    NoAdminPassword,
    /// A file could not be read.
    #[error("could not read {}: {source}", path.display())]
    ReadFile {
        /// File that was read.
        path: PathBuf,
        /// Original failure.
        source: std::io::Error,
    },
    /// The saved login is not in the expected form.
    #[error("the saved database login in {} is damaged; nothing was changed", path.display())]
    DamagedLogin {
        /// Damaged file.
        path: PathBuf,
    },
    /// The new login could not be saved.
    #[error("could not save the database login in {}: {source}", path.display())]
    SaveLogin {
        /// File that was written.
        path: PathBuf,
        /// Original failure.
        source: std::io::Error,
    },
    /// The first start failed on the database server.
    #[error("{source}")]
    Database {
        /// Credential-free failure.
        #[from]
        source: ProvisionError,
    },
    /// The listening address is not an IP address.
    #[error("REVAER_BIND_ADDR must be an IP address such as 0.0.0.0 or 127.0.0.1")]
    BindAddress,
}

const fn no_database(interrupted: bool) -> &'static str {
    if interrupted {
        "the first start did not finish; set REVAER_DATABASE_ADMIN_URL and REVAER_DATABASE_ADMIN_PASSWORD_FILE again to continue it"
    } else {
        "no database is set; use DATABASE_URL for one that is ready, or REVAER_DATABASE_ADMIN_URL and REVAER_DATABASE_ADMIN_PASSWORD_FILE for a first start"
    }
}

/// Turn the result of a run into an exit status.
///
/// A refused server and a failed first start are named on their own line first,
/// because both happen before logging begins.
pub fn startup_exit_code(result: AppResult<()>, diagnostic: &mut impl Write) -> ExitCode {
    match result {
        // The synchronous preflight already attempted its one bounded diagnostic.
        Err(AppError::Compliance { .. } | AppError::ComplianceDiagnostic { .. }) => {
            ExitCode::FAILURE
        }
        other => {
            if let Err(error) = &other
                && let Some(message) = operator_message(error)
                && let Err(source) = writeln!(diagnostic, "Revaer could not start: {message}")
            {
                tracing::error!(error = %source, "startup diagnostic could not be written");
            }
            other.report()
        }
    }
}

fn operator_message(error: &AppError) -> Option<String> {
    let mut cause: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(current) = cause {
        if let Some(startup) = current.downcast_ref::<StartupError>() {
            return Some(startup.to_string());
        }
        if let Some(refusal) = current.downcast_ref::<BaselineReadError>() {
            return refusal.is_unsupported_server().then(|| refusal.to_string());
        }
        cause = current.source();
    }
    None
}
