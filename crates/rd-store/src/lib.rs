//! SQLite persistence for packages, links and download state, plus the settings file and the
//! keychain password list.

mod passwords;
mod settings;
mod store;

pub use passwords::{
    KeychainPasswords, MemoryPasswords, PasswordError, PasswordStore, migrate_plain_passwords,
    plain_passwords,
};
pub use settings::{SettingsError, load_settings, save_settings};
pub use store::{Store, StoreError};
