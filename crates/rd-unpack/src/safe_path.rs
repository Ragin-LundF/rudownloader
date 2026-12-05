use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use crate::UnpackError;

/// Joins an archive entry name to `dest`, refusing absolute paths, drive letters, `..` (zip-slip),
/// `:` (drive letters, NTFS streams) and Windows device names.
///
/// shortcut: names that differ only in case or Unicode normalization (NFC/NFD) overwrite each other
/// on case-insensitive or normalizing file systems; detect collisions if users report lost files.
pub(crate) fn entry_path(dest: &Path, name: &str) -> Result<PathBuf, UnpackError> {
    let refuse = || UnpackError::UnsafePath(name.to_owned());
    if name.starts_with(['/', '\\']) || name.contains('\0') {
        return Err(refuse());
    }
    let mut path = dest.to_path_buf();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return Err(refuse()),
            part if part.contains(':') || is_windows_device(part) => return Err(refuse()),
            part => path.push(part),
        }
    }
    if path == dest {
        return Err(refuse());
    }
    Ok(path)
}

/// `CON`, `nul.txt`, `Com1.tar.gz`, ...: Windows opens the device instead of a file.
fn is_windows_device(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    matches!(
        stem.as_bytes(),
        b"CON"
            | b"PRN"
            | b"AUX"
            | b"NUL"
            | [b'C', b'O', b'M', b'1'..=b'9']
            | [b'L', b'P', b'T', b'1'..=b'9']
    )
}

/// Fails if `path` or one of its folders below `dest` is a symlink, so a write can't leave `dest`
/// through a link that an earlier entry created.
pub(crate) fn ensure_no_symlink(dest: &Path, path: &Path) -> Result<(), UnpackError> {
    let Ok(relative) = path.strip_prefix(dest) else {
        return Err(UnpackError::UnsafePath(path.display().to_string()));
    };
    let mut current = dest.to_path_buf();
    for part in relative {
        current.push(part);
        match current.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(UnpackError::Symlink(relative.display().to_string()));
            }
            Ok(_) => {}
            // Nothing below a missing folder exists yet.
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(crate) fn is_symlink_mode(mode: u32) -> bool {
    mode & 0o170_000 == 0o120_000
}

/// Writes one entry. Read errors come from the archive (wrong password or broken data), write errors
/// from the disk; they are told apart here because `io::copy` mixes them.
pub(crate) fn write_file(
    path: &Path,
    reader: &mut dyn Read,
    password: Option<&str>,
) -> Result<(), UnpackError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = File::create(path)?;
    // shortcut: no limit on the unpacked size or ratio (zip bombs); add one if a free-space check
    // before extraction is not enough.
    let mut buf = vec![0; 256 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(UnpackError::data(password, e)),
        };
        file.write_all(&buf[..n])?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_nested_names_inside_dest() {
        let dest = Path::new("/t");
        assert_eq!(
            entry_path(dest, "a/./b\\c.txt").unwrap(),
            Path::new("/t/a/b/c.txt")
        );
    }

    #[test]
    fn allows_names_that_only_look_like_devices() {
        for name in ["console.txt", "com10", "lpt0", "nul_file", "con-tents/a"] {
            assert!(entry_path(Path::new("/t"), name).is_ok(), "{name:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_writes_through_a_symlinked_folder() {
        let dest = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        fs::create_dir(dest.path().join("real")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dest.path().join("link")).unwrap();

        assert!(ensure_no_symlink(dest.path(), &dest.path().join("real/new/a.txt")).is_ok());
        for target in ["link", "link/a.txt", "link/sub/a.txt"] {
            assert!(
                matches!(
                    ensure_no_symlink(dest.path(), &dest.path().join(target)),
                    Err(UnpackError::Symlink(_))
                ),
                "{target}"
            );
        }
    }

    #[test]
    fn refuses_escaping_names() {
        for name in [
            "../x",
            "a/../../x",
            "/etc/passwd",
            "\\x",
            "C:\\x",
            "c:x",
            "",
            ".",
            "a\0b",
            "a:b",
            "dir/file.txt:stream",
            "CON",
            "sub/nul.txt",
            "Com1.tar.gz",
            "lpt9",
            "aux.",
        ] {
            assert!(
                matches!(
                    entry_path(Path::new("/t"), name),
                    Err(UnpackError::UnsafePath(_))
                ),
                "{name:?}"
            );
        }
    }
}
