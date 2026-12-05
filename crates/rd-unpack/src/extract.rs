use std::io::ErrorKind;
use std::iter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, process};

use crate::{ArchiveSet, UnpackError, format};

const STAGING_SUFFIX: &str = ".rd-extract";
static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// R26 options; both default on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtractOptions {
    /// Extract to `<folder>/<archive name>/` instead of the archive's folder.
    pub to_subfolder: bool,
    /// Delete all volumes after a successful extraction.
    pub delete_archives: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            to_subfolder: true,
            delete_archives: true,
        }
    }
}

/// Extracts `set` next to its first volume and returns the folder the files went to.
///
/// Tries no password first, then `passwords` in order. Each try extracts into a hidden staging
/// folder, so a wrong password or a broken archive leaves nothing behind; only a complete extraction
/// (all checksums verified by the format) is moved into place, and only then are volumes deleted.
pub fn extract(
    set: &ArchiveSet,
    passwords: &[String],
    options: ExtractOptions,
) -> Result<PathBuf, UnpackError> {
    let folder = set
        .volumes
        .first()
        .and_then(|first| first.parent())
        .ok_or_else(|| UnpackError::Archive("no volumes".into()))?;
    remove_stale_staging(folder)?;
    let staging = folder.join(format!(
        ".{}.{}-{}{STAGING_SUFFIX}",
        set.name,
        process::id(),
        STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = try_passwords(set, &staging, passwords)
        .and_then(|()| publish(&staging, folder, &set.name, options.to_subfolder));
    remove_dir_if_exists(&staging)?;
    let target = result?;
    if options.delete_archives {
        for volume in &set.volumes {
            fs::remove_file(volume)?;
        }
    }
    Ok(target)
}

fn try_passwords(
    set: &ArchiveSet,
    staging: &Path,
    passwords: &[String],
) -> Result<(), UnpackError> {
    for password in iter::once(None).chain(passwords.iter().map(|p| Some(p.as_str()))) {
        remove_dir_if_exists(staging)?;
        fs::create_dir_all(staging)?;
        match format::extract(set, staging, password) {
            Err(UnpackError::PasswordNeeded) => continue,
            result => return result,
        }
    }
    Err(UnpackError::PasswordNeeded)
}

/// Moves the staged files into place without overwriting anything.
fn publish(
    staging: &Path,
    folder: &Path,
    name: &str,
    to_subfolder: bool,
) -> Result<PathBuf, UnpackError> {
    if to_subfolder {
        let mut target = folder.join(name);
        for n in 2.. {
            if !taken(&target) {
                break;
            }
            target = folder.join(format!("{name} ({n})"));
        }
        fs::rename(staging, &target)?;
        return Ok(target);
    }
    let entries = fs::read_dir(staging)?.collect::<Result<Vec<_>, _>>()?;
    if let Some(existing) = entries
        .iter()
        .map(|e| folder.join(e.file_name()))
        .find(|p| taken(p))
    {
        return Err(UnpackError::Exists(existing));
    }
    for (done, entry) in entries.iter().enumerate() {
        if let Err(e) = fs::rename(entry.path(), folder.join(entry.file_name())) {
            // Best effort: put the moved entries back so a failed extraction leaves no part behind.
            for moved in &entries[..done] {
                let _ = fs::rename(folder.join(moved.file_name()), moved.path());
            }
            return Err(e.into());
        }
    }
    Ok(folder.to_path_buf())
}

/// Removes staging folders left by an earlier run that crashed; those of this process may still be
/// in use by a concurrent extraction.
fn remove_stale_staging(folder: &Path) -> Result<(), UnpackError> {
    let own = format!(".{}-", process::id());
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let stale = name.starts_with('.')
            && name.ends_with(STAGING_SUFFIX)
            && !name.contains(&own)
            && entry.file_type()?.is_dir();
        if stale {
            remove_dir_if_exists(&entry.path())?;
        }
    }
    Ok(())
}

/// Also true for a dangling symlink, which `exists` would miss.
fn taken(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn remove_dir_if_exists(path: &Path) -> Result<(), UnpackError> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
