use std::io::{ErrorKind, Write};
use std::path::Path;

use rd_core::Settings;

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("invalid settings file: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("cannot write settings: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Reads the TOML settings file; a missing file gives the defaults.
pub fn load_settings(path: &Path) -> Result<Settings, SettingsError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(toml::from_str(&text)?),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Settings::default()),
        Err(error) => Err(error.into()),
    }
}

/// Writes via a temp file and rename, so a crash never leaves a half-written file.
pub fn save_settings(path: &Path, settings: &Settings) -> Result<(), SettingsError> {
    let temp = path.with_extension("toml.tmp");
    let mut file = std::fs::File::create(&temp)?;
    file.write_all(toml::to_string(settings)?.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&temp, path)?;
    Ok(())
}
