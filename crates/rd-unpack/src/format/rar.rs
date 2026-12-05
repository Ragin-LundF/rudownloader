use std::fs;
use std::path::{Path, PathBuf};

use unrar::Archive;
use unrar::error::{Code, UnrarError};

use crate::UnpackError;
use crate::safe_path::{ensure_no_symlink, entry_path, is_symlink_mode};

/// Windows `FILE_ATTRIBUTE_REPARSE_POINT`: symlinks and junctions.
const REPARSE_POINT: u32 = 0x400;
/// Unix file type bits; set when the archive was made on Unix, never in Windows attributes we accept.
const UNIX_FILE_TYPE: u32 = 0o170_000;

/// unRAR finds the following volumes itself, starting from the first one.
pub(super) fn extract(
    volumes: &[PathBuf],
    dest: &Path,
    password: Option<&str>,
) -> Result<(), UnpackError> {
    let Some(first) = volumes.first() else {
        return Err(UnpackError::Archive("no volumes".into()));
    };
    let archive = match password {
        Some(password) => Archive::with_password(first, password),
        None => Archive::new(first),
    };
    let mut open = archive
        .open_for_processing()
        .map_err(|e| error(e, password))?;
    while let Some(header) = open.read_header().map_err(|e| error(e, password))? {
        let entry = header.entry();
        let name = entry.filename.to_string_lossy().into_owned();
        let path = entry_path(dest, &name)?;
        if is_link(entry.file_attr) {
            return Err(UnpackError::Symlink(name));
        }
        ensure_no_symlink(dest, &path)?;
        open = if entry.is_directory() {
            fs::create_dir_all(&path)?;
            header.skip()
        } else {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            // unRAR checks the CRC while extracting and reports `BadData` on a mismatch.
            header.extract_to(&path)
        }
        .map_err(|e| error(e, password))?;
        // The unrar crate hides RAR5 redirect (link) headers, and unRAR creates such links itself.
        if path.symlink_metadata().is_ok_and(|meta| meta.is_symlink()) {
            return Err(UnpackError::Symlink(name));
        }
    }
    Ok(())
}

/// `file_attr` holds a Unix mode or Windows attributes, depending on where the archive was made.
fn is_link(file_attr: u32) -> bool {
    match file_attr & UNIX_FILE_TYPE {
        0 => file_attr & REPARSE_POINT != 0,
        _ => is_symlink_mode(file_attr),
    }
}

fn error(error: UnrarError, password: Option<&str>) -> UnpackError {
    match error.code {
        Code::MissingPassword | Code::BadPassword => UnpackError::PasswordNeeded,
        Code::BadData => UnpackError::data(password, error),
        _ => UnpackError::Archive(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_told_from_unix_modes_and_windows_attributes() {
        assert!(is_link(0o120_777));
        assert!(is_link(0x400 | 0x10));
        assert!(!is_link(0o100_644));
        // Unix setgid (0o2000 = 0x400) on a folder is no reparse point.
        assert!(!is_link(0o042_775));
        assert!(!is_link(0x20));
    }
}
