//! Files dropped onto the window (R3): plain text files with links go to Add links. Containers
//! (DLC, CCF) come later (Q8).

use std::io::Read;
use std::path::Path;

use rd_extract::extract_urls;

/// Larger files are not read: a link list is a few KiB.
pub const MAX_BYTES: u64 = 1024 * 1024;
/// Files beyond this many in one drop are ignored.
pub const MAX_FILES: usize = 50;

/// Why a dropped file was not read; `Display` is the toast text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Rejection {
    #[error("not a regular file")]
    NotRegularFile,
    #[error("too large")]
    TooLarge,
    #[error("unreadable")]
    Unreadable,
    /// Also binary files (they contain NUL bytes).
    #[error("no links found")]
    NoLinks,
}

impl Rejection {
    /// The reason in the UI language.
    pub fn key(&self) -> &'static str {
        match self {
            Self::NotRegularFile => "drop.not_file",
            Self::TooLarge => "drop.too_large",
            Self::Unreadable => "drop.unreadable",
            Self::NoLinks => "drop.no_links",
        }
    }
}

/// The text of a dropped regular file of at most [`MAX_BYTES`] with at least one link. Blocks on
/// slow disks: call it off the UI thread. Invalid UTF-8 is replaced, so other encodings still work.
pub fn links_text(path: &Path) -> Result<String, Rejection> {
    // Checked before opening: opening a FIFO or device would block or have side effects.
    let metadata = std::fs::metadata(path).map_err(|_| Rejection::Unreadable)?;
    if !metadata.is_file() {
        return Err(Rejection::NotRegularFile);
    }
    if metadata.len() > MAX_BYTES {
        return Err(Rejection::TooLarge);
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| Rejection::Unreadable)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Rejection::TooLarge);
    }
    if bytes.contains(&0) {
        return Err(Rejection::NoLinks);
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if extract_urls(&text).is_empty() {
        return Err(Rejection::NoLinks);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn reads_text_files_with_links_of_any_extension() {
        let dir = tempfile::tempdir().unwrap();
        let text = "text=https://files.example.org/a.zip\npackageName=demo\n";
        let crawljob = file(&dir, "demo.crawljob", text.as_bytes());
        assert_eq!(links_text(&crawljob).as_deref(), Ok(text));
    }

    #[test]
    fn reads_non_utf8_link_lists() {
        let dir = tempfile::tempdir().unwrap();
        let latin1 = file(
            &dir,
            "liste.txt",
            b"Gr\xfc\xdfe https://files.example.org/a.zip\n",
        );
        let text = links_text(&latin1).unwrap();
        assert!(text.contains("https://files.example.org/a.zip"));
    }

    #[test]
    fn names_why_a_file_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let binary = file(&dir, "a.png", b"\x89PNG\0https://files.example.org/a");
        let no_links = file(&dir, "notes.txt", b"just words");
        let mut big = b"https://files.example.org/a ".to_vec();
        big.resize(MAX_BYTES as usize + 1, b'x');
        let too_large = file(&dir, "big.txt", &big);
        let at_cap = file(&dir, "cap.txt", &big[..MAX_BYTES as usize]);
        assert_eq!(links_text(&binary), Err(Rejection::NoLinks));
        assert_eq!(links_text(&no_links), Err(Rejection::NoLinks));
        assert_eq!(links_text(&too_large), Err(Rejection::TooLarge));
        assert!(links_text(&at_cap).is_ok());
        assert_eq!(
            links_text(&dir.path().join("gone.txt")),
            Err(Rejection::Unreadable)
        );
        assert_eq!(links_text(dir.path()), Err(Rejection::NotRegularFile));
    }

    /// Opening a FIFO without a writer blocks forever; this test would hang if it were opened.
    #[cfg(unix)]
    #[test]
    fn rejects_fifos_and_links_to_them_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let link = dir.path().join("pipe.txt");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        assert_eq!(links_text(&fifo), Err(Rejection::NotRegularFile));
        assert_eq!(links_text(&link), Err(Rejection::NotRegularFile));
    }
}
