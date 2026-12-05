//! Archive passwords (R25) live in the OS keychain (Q12), never in the settings file.

use std::sync::{Mutex, PoisonError};

use rd_core::Settings;

/// Where the archive password list is kept. Tests use [`MemoryPasswords`].
pub trait PasswordStore: Send + Sync {
    /// In the order they are tried.
    fn load(&self) -> Result<Vec<String>, PasswordError>;
    fn save(&self, passwords: &[String]) -> Result<(), PasswordError>;
}

#[derive(Debug, thiserror::Error)]
#[error("keychain: {0}")]
pub struct PasswordError(pub String);

/// Settings-file key of a plain password list, moved into the keychain on load.
const PLAIN_PASSWORDS_KEY: &str = "archive_passwords";

const ACCOUNT: &str = "archive-passwords";

/// The whole list as one keychain item, one password per line.
pub struct KeychainPasswords {
    service: String,
}

impl KeychainPasswords {
    pub fn new(service: &str) -> Self {
        Self {
            service: service.to_owned(),
        }
    }

    fn entry(&self) -> Result<keyring::Entry, PasswordError> {
        keyring::Entry::new(&self.service, ACCOUNT).map_err(keychain_error)
    }
}

impl PasswordStore for KeychainPasswords {
    fn load(&self) -> Result<Vec<String>, PasswordError> {
        match self.entry()?.get_password() {
            Ok(list) => Ok(list.lines().map(str::to_owned).collect()),
            Err(keyring::Error::NoEntry) => Ok(Vec::new()),
            Err(error) => Err(keychain_error(error)),
        }
    }

    fn save(&self, passwords: &[String]) -> Result<(), PasswordError> {
        let entry = self.entry()?;
        if passwords.is_empty() {
            return match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => Err(keychain_error(error)),
            };
        }
        entry
            .set_password(&passwords.join("\n"))
            .map_err(keychain_error)
    }
}

fn keychain_error(error: keyring::Error) -> PasswordError {
    PasswordError(error.to_string())
}

#[derive(Default)]
pub struct MemoryPasswords(Mutex<Vec<String>>);

impl PasswordStore for MemoryPasswords {
    fn load(&self) -> Result<Vec<String>, PasswordError> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone())
    }

    fn save(&self, passwords: &[String]) -> Result<(), PasswordError> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = passwords.to_vec();
        Ok(())
    }
}

/// The plain `archive_passwords` list (array or single value) still in `settings`; numbers count as
/// their text, so nothing typed there is lost.
pub fn plain_passwords(settings: &Settings) -> Vec<String> {
    let text = |value: &toml::Value| {
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned)
    };
    let items: Vec<String> = match settings.plugins.get(PLAIN_PASSWORDS_KEY) {
        Some(toml::Value::Array(items)) => items.iter().map(text).collect(),
        Some(value) => vec![text(value)],
        None => Vec::new(),
    };
    items
        .iter()
        .flat_map(|item| item.lines())
        .filter(|password| !password.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Moves the [`plain_passwords`] from `settings` into `store`, after the passwords already there and
/// without duplicates. The settings keep them until the store took them, so a failing keychain loses
/// nothing. Returns whether `settings` changed and should be saved.
pub fn migrate_plain_passwords(
    settings: &mut Settings,
    store: &dyn PasswordStore,
) -> Result<bool, PasswordError> {
    if !settings.plugins.contains_key(PLAIN_PASSWORDS_KEY) {
        return Ok(false);
    }
    let mut passwords = store.load()?;
    for password in plain_passwords(settings) {
        if !passwords.contains(&password) {
            passwords.push(password);
        }
    }
    store.save(&passwords)?;
    settings.plugins.remove(PLAIN_PASSWORDS_KEY);
    Ok(true)
}
