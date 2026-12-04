//! SQLite persistence for packages, links and download state, plus the settings file.

mod settings;
mod store;

pub use settings::{SettingsError, load_settings, save_settings};
pub use store::{Store, StoreError};
