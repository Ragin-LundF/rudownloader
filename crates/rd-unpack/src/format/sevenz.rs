use std::fs::{self, File};
use std::path::{Path, PathBuf};

use sevenz_rust2::{ArchiveReader, Error, Password};

use super::joined::Joined;
use crate::UnpackError;
use crate::safe_path::{entry_path, is_symlink_mode, write_file};

/// Set in 7z's Windows attributes when the high 16 bits carry a Unix mode.
const UNIX_EXTENSION: u32 = 0x8000;

pub(super) fn extract(
    volumes: &[PathBuf],
    dest: &Path,
    password: Option<&str>,
) -> Result<(), UnpackError> {
    let source = Joined::open(volumes)?;
    let mut reader =
        ArchiveReader::new(source, password.map_or_else(Password::empty, Password::new))
            .map_err(|e| error(e, password))?;
    // Our own errors leave the callback through this slot; the crate only carries its own type.
    let mut failure = None;
    let result = reader.for_each_entries(|entry, data| {
        let written = write_entry(dest, entry, data, password);
        written.map_err(|e| {
            failure = Some(e);
            Error::Other("stopped".into())
        })?;
        Ok(true)
    });
    match (failure, result) {
        (Some(e), _) => Err(e),
        (None, Err(e)) => Err(error(e, password)),
        (None, Ok(())) => Ok(()),
    }
}

fn write_entry(
    dest: &Path,
    entry: &sevenz_rust2::ArchiveEntry,
    data: &mut dyn std::io::Read,
    password: Option<&str>,
) -> Result<(), UnpackError> {
    let name = entry.name();
    let path = entry_path(dest, name)?;
    let attributes = entry.windows_attributes();
    if entry.has_windows_attributes
        && attributes & UNIX_EXTENSION != 0
        && is_symlink_mode(attributes >> 16)
    {
        return Err(UnpackError::Symlink(name.to_owned()));
    }
    if entry.is_directory() {
        fs::create_dir_all(&path)?;
    } else if entry.has_stream() {
        write_file(&path, data, password)?;
    } else {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        File::create(&path)?;
    }
    Ok(())
}

fn error(error: Error, password: Option<&str>) -> UnpackError {
    match error {
        Error::PasswordRequired | Error::MaybeBadPassword(_) => UnpackError::PasswordNeeded,
        Error::ChecksumVerificationFailed | Error::NextHeaderCrcMismatch | Error::Io(..) => {
            UnpackError::data(password, error)
        }
        e => UnpackError::Archive(e.to_string()),
    }
}
