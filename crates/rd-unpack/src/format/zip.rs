use std::fs;
use std::path::{Path, PathBuf};

use zip::ZipArchive;
use zip::read::ZipReadOptions;
use zip::result::ZipError;

use super::joined::Joined;
use crate::UnpackError;
use crate::safe_path::{entry_path, write_file};

pub(super) fn extract(
    volumes: &[PathBuf],
    dest: &Path,
    password: Option<&str>,
) -> Result<(), UnpackError> {
    let mut archive = ZipArchive::new(Joined::open(volumes)?).map_err(|e| error(e, password))?;
    for index in 0..archive.len() {
        let options = ZipReadOptions::new().password(password.map(str::as_bytes));
        let mut entry = archive
            .by_index_with_options(index, options)
            .map_err(|e| error(e, password))?;
        let name = entry.name().map_err(|e| error(e, password))?.into_owned();
        let path = entry_path(dest, &name)?;
        if entry.is_symlink() {
            return Err(UnpackError::Symlink(name));
        }
        if entry.is_dir() {
            fs::create_dir_all(&path)?;
        } else {
            // Reading to the end checks the CRC (and the AES HMAC).
            write_file(&path, &mut entry, password)?;
        }
    }
    Ok(())
}

fn error(error: ZipError, password: Option<&str>) -> UnpackError {
    match error {
        ZipError::InvalidPassword => UnpackError::PasswordNeeded,
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => UnpackError::PasswordNeeded,
        ZipError::Io(e) => UnpackError::data(password, e),
        e => UnpackError::Archive(e.to_string()),
    }
}
