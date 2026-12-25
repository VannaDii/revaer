//! Find the database login: given, saved, or created by a first start.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use revaer_data::provision::{PACKAGED_INIT, Provisioner, new_password};
use serde::{Deserialize, Serialize};

use crate::startup::StartupError;

/// Where startup may find or create its database login.
pub(super) struct DatabaseSettings {
    pub(super) database_url: Option<String>,
    pub(super) admin_url: Option<String>,
    pub(super) admin_password_file: Option<PathBuf>,
    pub(super) saved_login: PathBuf,
    /// Name of the database a first start creates.
    pub(super) database: String,
}

impl DatabaseSettings {
    /// Return the address of the login to run with.
    pub(super) async fn resolve(self) -> Result<String, StartupError> {
        if let Some(url) = self.database_url {
            return Ok(url);
        }
        let saved = SavedLogin::read(&self.saved_login)?;
        if let Some(SavedLogin {
            state: State::Ready,
            url,
        }) = saved
        {
            return Ok(url);
        }
        let Some(admin_url) = self.admin_url else {
            return Err(StartupError::NoDatabase {
                interrupted: saved.is_some(),
            });
        };
        let password = admin_password(&admin_url, self.admin_password_file.as_deref())?;
        first_start(&admin_url, &password, &self.database, &self.saved_login).await
    }
}

/// Prepare the server and return the address of the restricted login.
///
/// The new password is saved before the server learns it, so an interrupted
/// start can always continue.
async fn first_start(
    admin_url: &str,
    admin_password: &str,
    database: &str,
    saved_login: &Path,
) -> Result<String, StartupError> {
    let mut server = Provisioner::connect(admin_url, Some(admin_password), database).await?;
    server.require_supported_server()?;
    server.lock().await?;
    // Another start may have saved a login while this one waited.
    let password = match SavedLogin::read(saved_login)? {
        Some(SavedLogin {
            state: State::Ready,
            url,
        }) => {
            server.close().await?;
            return Ok(url);
        }
        Some(SavedLogin {
            state: State::Pending,
            url,
        }) => server.resume_password(&url)?,
        None => {
            server.require_unclaimed().await?;
            let password = new_password();
            SavedLogin {
                state: State::Pending,
                url: server.runtime_url(&password),
            }
            .write(saved_login)?;
            password
        }
    };
    server.create_roles(&password).await?;
    server.create_database().await?;
    server.load_schema(PACKAGED_INIT).await?;
    server.disable_owner().await?;
    server.verify_runtime(&password).await?;
    let ready = SavedLogin {
        state: State::Ready,
        url: server.runtime_url(&password),
    };
    ready.write(saved_login)?;
    server.close().await?;
    Ok(ready.url)
}

/// Read the admin password. It has one place, so the address may not carry one.
fn admin_password(admin_url: &str, file: Option<&Path>) -> Result<String, StartupError> {
    let address = reqwest::Url::parse(admin_url)
        .map_err(|_| revaer_data::provision::ProvisionError::InvalidAddress)?;
    if address.password().is_some() || address.query_pairs().any(|(key, _)| key == "password") {
        return Err(StartupError::PasswordInAdminAddress);
    }
    let file = file.ok_or(StartupError::NoAdminPassword)?;
    let content = std::fs::read_to_string(file).map_err(|source| StartupError::ReadFile {
        path: file.to_path_buf(),
        source,
    })?;
    let password = content.trim_end_matches(['\r', '\n']);
    if password.is_empty() {
        return Err(StartupError::NoAdminPassword);
    }
    Ok(password.to_owned())
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    /// The first start has not finished.
    Pending,
    /// The database is complete and checked.
    Ready,
}

/// The restricted login as saved on disk. It has no `Debug`, because it holds the password.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SavedLogin {
    state: State,
    url: String,
}

impl SavedLogin {
    fn read(path: &Path) -> Result<Option<Self>, StartupError> {
        let content = match std::fs::read(path) {
            Ok(content) => content,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(StartupError::ReadFile {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        // The parser's message could repeat part of the file.
        serde_json::from_slice(&content)
            .map(Some)
            .map_err(|_| StartupError::DamagedLogin {
                path: path.to_path_buf(),
            })
    }

    /// Replace the file in one step, so that a crash leaves the old or the new one.
    fn write(&self, path: &Path) -> Result<(), StartupError> {
        self.replace(path)
            .map_err(|source| StartupError::SaveLogin {
                path: path.to_path_buf(),
                source,
            })
    }

    fn replace(&self, path: &Path) -> std::io::Result<()> {
        let folder = path.parent().ok_or(ErrorKind::InvalidInput)?;
        let staged = path.with_extension("json.new");
        match std::fs::remove_file(&staged) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&staged)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        std::fs::rename(&staged, path)?;
        File::open(folder)?.sync_all()
    }
}

#[cfg(test)]
mod tests;
