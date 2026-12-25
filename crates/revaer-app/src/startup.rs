//! Exit status and operator diagnostic for a finished run.

use std::error::Error;
use std::io::Write;
use std::process::{ExitCode, Termination};

use revaer_data::baseline::BaselineReadError;

use crate::{AppError, AppResult};

/// Turn the result of a run into an exit status.
///
/// A refused database server is named on its own line first, because startup
/// checks the server before logging begins.
pub fn startup_exit_code(result: AppResult<()>, diagnostic: &mut impl Write) -> ExitCode {
    match result {
        // The synchronous preflight already attempted its one bounded diagnostic.
        Err(AppError::Compliance { .. } | AppError::ComplianceDiagnostic { .. }) => {
            ExitCode::FAILURE
        }
        other => {
            if let Err(error) = &other
                && let Some(refusal) = refused_server(error)
                && let Err(source) = writeln!(diagnostic, "Revaer could not start: {refusal}")
            {
                tracing::error!(error = %source, "startup diagnostic could not be written");
            }
            other.report()
        }
    }
}

fn refused_server(error: &AppError) -> Option<&BaselineReadError> {
    let mut cause: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(current) = cause {
        if let Some(refusal) = current.downcast_ref::<BaselineReadError>() {
            return refusal.is_unsupported_server().then_some(refusal);
        }
        cause = current.source();
    }
    None
}
