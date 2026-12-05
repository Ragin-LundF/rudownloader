//! Imported cookies.txt files (04 R3, R6): one private master copy per account in `<data>/accounts`.
//! rd-ytdlp makes the short-lived per-run copies in `<data>/accounts/tmp`, because yt-dlp rewrites
//! the file it reads; start-up removes the ones a crash left.
//! Cookie content is never logged, kept in memory longer than a copy needs, or put into an error.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use rd_core::{AccountId, Site};

/// Larger files are no browser cookie export.
const MAX_COOKIE_FILE: u64 = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("the file is not a cookies.txt file (Netscape format)")]
    NotCookieFile,
    #[error("the file contains no cookie for this site")]
    NoSiteCookie,
    #[error("the file cannot be read or stored: {0}")]
    Io(#[from] io::Error),
}

pub struct CookieStore {
    dir: PathBuf,
}

impl CookieStore {
    pub fn in_dir(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("accounts"),
        }
    }

    /// Validates `original` and copies it to the account's master file (0600, folder 0700). The
    /// original is only read.
    pub fn import(&self, id: AccountId, site: &Site, original: &Path) -> Result<(), ImportError> {
        let mut content = Vec::new();
        File::open(original)?
            .take(MAX_COOKIE_FILE + 1)
            .read_to_end(&mut content)?;
        if content.len() as u64 > MAX_COOKIE_FILE {
            return Err(ImportError::NotCookieFile);
        }
        let text = std::str::from_utf8(&content).map_err(|_| ImportError::NotCookieFile)?;
        check_cookie_file(text, site)?;
        create_private_dir(&self.dir)?;
        write_private(&self.master(id), &mut content.as_slice())?;
        Ok(())
    }

    /// Deletes the account's master file; one that is already gone is fine.
    pub fn remove(&self, id: AccountId) -> io::Result<()> {
        match fs::remove_file(self.master(id)) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Removes per-run copies a crash left behind; call at start-up, before any run. rd-ytdlp
    /// makes them in `tmp/` beside the master (`CookieSource::file`).
    pub fn remove_temp_copies(&self) {
        let _ = fs::remove_dir_all(self.dir.join("tmp"));
    }

    /// The account's master file, for `rd_ytdlp::CookieSource::file`.
    pub fn master(&self, id: AccountId) -> PathBuf {
        self.dir.join(format!("{id}.cookies.txt"))
    }
}

/// The checks yt-dlp makes (first line holds the Netscape magic, entries have seven tab-separated
/// fields), plus at least one cookie of `site`.
fn check_cookie_file(text: &str, site: &Site) -> Result<(), ImportError> {
    let mut lines = text.lines();
    let magic = lines.next().unwrap_or_default();
    if !(magic.contains("# HTTP Cookie File") || magic.contains("# Netscape HTTP Cookie File")) {
        return Err(ImportError::NotCookieFile);
    }
    let has_site_cookie = lines
        .map(|line| line.strip_prefix("#HttpOnly_").unwrap_or(line))
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            (fields.len() == 7).then_some(fields[0])
        })
        .any(|domain| site.matches_host(domain.trim_start_matches('.')));
    if has_site_cookie {
        Ok(())
    } else {
        Err(ImportError::NoSiteCookie)
    }
}

/// Created with mode 0700 (no chmod afterwards); an existing folder is used as it is.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// A new file (never an existing one or a symlink's target), created with mode 0600. A file it
/// created but could not fill is removed again.
fn write_private(path: &Path, content: &mut impl Read) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    io::copy(content, &mut file)
        .and_then(|_| file.flush())
        .inspect_err(|_| {
            let _ = fs::remove_file(path);
        })
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use rd_core::{Account, AccountSource};

    use super::*;

    const MARKER: &str = "SECRETMARKER4711";

    fn youtube() -> &'static Site {
        Site::by_key("youtube").unwrap()
    }

    fn cookie_file(dir: &Path, content: &str) -> PathBuf {
        let path = dir.join("picked.txt");
        fs::write(&path, content).unwrap();
        path
    }

    fn netscape(domain: &str) -> String {
        format!(
            "# Netscape HTTP Cookie File\n\n#HttpOnly_{domain}\tTRUE\t/\tTRUE\t1893456000\tLOGIN_INFO\t{MARKER}\n"
        )
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn import_stores_a_private_independent_copy_and_remove_deletes_it() {
        let data = tempfile::tempdir().unwrap();
        let store = CookieStore::in_dir(data.path());
        let original = cookie_file(data.path(), &netscape(".youtube.com"));
        let id = AccountId::generate();

        store.import(id, youtube(), &original).unwrap();

        let master = store.master(id);
        assert_eq!(mode(&data.path().join("accounts")), 0o700);
        assert_eq!(mode(&master), 0o600);
        fs::write(&original, "changed").unwrap();
        assert!(fs::read_to_string(&master).unwrap().contains(MARKER));

        store.remove(id).unwrap();
        assert!(!master.exists());
        store.remove(id).unwrap();
    }

    #[test]
    fn import_rejects_files_that_are_not_cookies_of_the_site() {
        let data = tempfile::tempdir().unwrap();
        let store = CookieStore::in_dir(data.path());
        let cases = [
            ("just some text\n".to_owned(), "not cookie"),
            (
                format!("[{{\"name\":\"x\",\"value\":\"{MARKER}\"}}]"),
                "json",
            ),
            (netscape(".notyoutube.com"), "other site"),
            (netscape("youtube.com.evil.example"), "look-alike"),
        ];
        for (content, case) in cases {
            let original = cookie_file(data.path(), &content);

            let error = store
                .import(AccountId::generate(), youtube(), &original)
                .unwrap_err();

            assert!(
                matches!(
                    error,
                    ImportError::NotCookieFile | ImportError::NoSiteCookie
                ),
                "{case}"
            );
            assert!(!error.to_string().contains(MARKER), "{case}");
        }
        let invalid_utf8 = data.path().join("binary");
        fs::write(&invalid_utf8, [0xff, 0xfe, 0x00]).unwrap();
        assert!(matches!(
            store.import(AccountId::generate(), youtube(), &invalid_utf8),
            Err(ImportError::NotCookieFile)
        ));
        let accounts = data.path().join("accounts");
        assert!(!accounts.exists() || fs::read_dir(accounts).unwrap().next().is_none());
    }

    #[test]
    fn start_up_removes_leftover_copies_but_keeps_masters() {
        let data = tempfile::tempdir().unwrap();
        let store = CookieStore::in_dir(data.path());
        let id = AccountId::generate();
        store
            .import(
                id,
                youtube(),
                &cookie_file(data.path(), &netscape(".youtube.com")),
            )
            .unwrap();
        let tmp = data.path().join("accounts/tmp");
        fs::create_dir(&tmp).unwrap();
        fs::write(tmp.join("left.cookies.txt-0"), MARKER).unwrap();

        store.remove_temp_copies();

        assert!(!tmp.exists());
        assert!(store.master(id).exists());
    }

    #[test]
    fn debug_of_an_imported_account_shows_no_cookie_content() {
        let data = tempfile::tempdir().unwrap();
        let store = CookieStore::in_dir(data.path());
        let id = AccountId::generate();
        store
            .import(
                id,
                youtube(),
                &cookie_file(data.path(), &netscape(".youtube.com")),
            )
            .unwrap();
        let account = Account {
            id,
            site: "youtube".to_owned(),
            enabled: true,
            source: AccountSource::CookieFile {
                file_name: "picked.txt".to_owned(),
            },
            label: None,
        };

        let debug = format!("{account:?}");

        assert!(!debug.contains(MARKER));
    }
}
