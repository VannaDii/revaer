#![forbid(unsafe_code)]
#![deny(
    warnings,
    dead_code,
    unused,
    unused_imports,
    unused_must_use,
    unreachable_pub,
    clippy::all,
    clippy::pedantic,
    rustdoc::broken_intra_doc_links,
    rustdoc::bare_urls,
    missing_docs
)]

//! Binary entrypoint that wires the Revaer services together and launches the
//! async orchestrators.

use revaer_app::{run_app, startup_exit_code};
use std::process::ExitCode;

/// Bootstraps the Revaer application and blocks until shutdown.
#[tokio::main]
async fn main() -> ExitCode {
    startup_exit_code(run_app().await, &mut std::io::stderr())
}

#[cfg(test)]
mod tests {
    use super::*;
    use revaer_app::AppError;

    #[test]
    fn compliance_errors_exit_unsuccessfully_without_error_reporting() {
        use revaer_api::app::compliance::ComplianceMetadataError;
        let mut diagnostic = Vec::new();
        for source in [
            ComplianceMetadataError::Read {
                source: std::io::ErrorKind::NotFound.into(),
            },
            ComplianceMetadataError::Read {
                source: std::io::ErrorKind::PermissionDenied.into(),
            },
            ComplianceMetadataError::MissingDigest,
            ComplianceMetadataError::WrongDigestType,
            ComplianceMetadataError::InvalidDigest,
        ] {
            assert_eq!(
                startup_exit_code(Err(AppError::Compliance { source }), &mut diagnostic),
                ExitCode::FAILURE
            );
        }
        let json_error = serde_json::from_str::<serde_json::Value>("{");
        assert!(json_error.is_err());
        if let Err(source) = json_error {
            assert_eq!(
                startup_exit_code(
                    Err(AppError::Compliance {
                        source: ComplianceMetadataError::MalformedJson { source },
                    }),
                    &mut diagnostic
                ),
                ExitCode::FAILURE
            );
        }
        assert_eq!(
            startup_exit_code(
                Err(AppError::ComplianceDiagnostic {
                    compliance: ComplianceMetadataError::MissingDigest,
                    source: std::io::ErrorKind::BrokenPipe.into(),
                }),
                &mut diagnostic
            ),
            ExitCode::FAILURE
        );
        assert!(diagnostic.is_empty());
    }

    #[test]
    fn failures_other_than_a_refused_server_print_no_extra_line() {
        let mut diagnostic = Vec::new();
        let missing = AppError::MissingEnv {
            name: "DATABASE_URL",
        };
        assert_eq!(
            startup_exit_code(Err(missing), &mut diagnostic),
            ExitCode::FAILURE
        );
        assert_eq!(
            startup_exit_code(Ok(()), &mut diagnostic),
            ExitCode::SUCCESS
        );
        assert!(diagnostic.is_empty());
    }
}
