//! One extractor per format. Each writes every entry below `dest` (via `safe_path`) and returns
//! `PasswordNeeded` when the given password (or none) does not open the archive.

mod joined;
mod rar;
mod sevenz;
mod zip;

use std::path::Path;

use crate::{ArchiveKind, ArchiveSet, UnpackError};

pub(crate) fn extract(
    set: &ArchiveSet,
    dest: &Path,
    password: Option<&str>,
) -> Result<(), UnpackError> {
    match set.kind {
        ArchiveKind::Zip => zip::extract(&set.volumes, dest, password),
        ArchiveKind::SevenZip => sevenz::extract(&set.volumes, dest, password),
        ArchiveKind::Rar => rar::extract(&set.volumes, dest, password),
    }
}
