//! Site accounts for yt-dlp (04 R5, R6, R8, Q-327): every run starts without cookies; only a
//! login-needed failure is repeated once with the first account of the URL's site. Cookie values
//! never pass through this module: browser accounts are read by yt-dlp itself, cookie files are
//! copied byte for byte into a private per-run file.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rd_core::{AccountId, Browser, Site};
use url::Url;

/// One account handed to yt-dlp, in the user's order. Built by the composition root from the
/// account settings.
#[derive(Clone)]
pub struct CookieSource {
    account: AccountId,
    site: &'static Site,
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Browser {
        browser: Browser,
        profile: Option<String>,
    },
    /// The master cookies.txt; never passed to yt-dlp, which rewrites the file it reads.
    File(PathBuf),
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidBrowser {
    #[error("invalid browser profile name")]
    Profile,
    /// A browser this version does not know (settings from a newer version).
    #[error("unknown browser")]
    Unknown,
}

/// What a run did with an account, for the caller to remember the account on the link or to mark
/// it `bad` with a note (R8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountUse {
    /// The link needed the account; later runs for it can pass it right away.
    Used(AccountId),
    /// The account's cookies did not work; the result is that of the run with them.
    Failed {
        account: AccountId,
        problem: CookieProblem,
    },
}

/// Told what a run did with an account, with the URL yt-dlp ran on; set by the composition root.
pub type AccountCallback = Arc<dyn Fn(&Url, AccountUse) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieProblem {
    /// The site rejected the cookies (rotated in the browser, or signed out).
    Rejected,
    /// Still asked to sign in with the cookies: no login cookies were found.
    NotSignedIn,
    /// The browser's cookies could not be decrypted (macOS keychain denied).
    CannotDecrypt,
    /// The browser profile or its cookie database was not found.
    NotFound,
    /// The account's cookie file could not be copied for the run.
    Unreadable,
}

impl CookieSource {
    /// `profile` becomes part of yt-dlp's `BROWSER[:PROFILE]` argument, so characters with a meaning
    /// there (`:` `+`, `/` = a path), control characters and a leading `-` are refused. An account
    /// with an unknown browser is refused too: the caller skips it.
    pub fn browser(
        account: AccountId,
        site: &'static Site,
        browser: Browser,
        profile: Option<String>,
    ) -> Result<Self, InvalidBrowser> {
        if matches!(browser, Browser::Unknown(_)) {
            return Err(InvalidBrowser::Unknown);
        }
        if let Some(name) = &profile {
            let refused = |c: char| matches!(c, ':' | '+' | '/') || c.is_control();
            if name.is_empty() || name.starts_with('-') || name.contains(refused) {
                return Err(InvalidBrowser::Profile);
            }
        }
        Ok(Self {
            account,
            site,
            kind: Kind::Browser { browser, profile },
        })
    }

    /// `master` is the account's private cookies.txt; each run gets a copy in `tmp/` beside it.
    pub fn file(account: AccountId, site: &'static Site, master: PathBuf) -> Self {
        Self {
            account,
            site,
            kind: Kind::File(master),
        }
    }

    fn covers(&self, url: &Url) -> bool {
        url.host_str()
            .is_some_and(|host| self.site.matches_host(host))
    }

    pub(crate) fn browser_kind(&self) -> Option<&Browser> {
        match &self.kind {
            Kind::Browser { browser, .. } => Some(browser),
            Kind::File(_) => None,
        }
    }

    pub(crate) fn prepare(&self) -> io::Result<RunCookies> {
        match &self.kind {
            Kind::Browser { browser, profile } => {
                let mut value = browser.name().to_owned();
                if let Some(profile) = profile {
                    value = format!("{value}:{profile}");
                }
                Ok(RunCookies {
                    args: vec!["--cookies-from-browser".into(), value.into()],
                    _copy: None,
                })
            }
            Kind::File(master) => {
                let copy = TempCopy::of(master)?;
                Ok(RunCookies {
                    args: vec!["--cookies".into(), copy.0.clone().into()],
                    _copy: Some(copy),
                })
            }
        }
    }
}

/// Profile names and file paths are not secrets but personal; logs need neither.
impl fmt::Debug for CookieSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match &self.kind {
            Kind::Browser { browser, .. } => browser.name(),
            Kind::File(_) => "file",
        };
        f.debug_struct("CookieSource")
            .field("account", &self.account)
            .field("site", &self.site.key)
            .field("kind", &kind)
            .finish_non_exhaustive()
    }
}

/// yt-dlp arguments for one run; a cookie-file copy lives as long as this value (also on cancel).
pub(crate) struct RunCookies {
    pub(crate) args: Vec<OsString>,
    _copy: Option<TempCopy>,
}

struct TempCopy(PathBuf);

impl TempCopy {
    /// `<master folder>/tmp/<master name>-<n>`: 0600 in a 0700 folder, created that way.
    fn of(master: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (Some(folder), Some(name)) = (master.parent(), master.file_name()) else {
            return Err(ErrorKind::InvalidInput.into());
        };
        let tmp = folder.join("tmp");
        create_private_dir(&tmp)?;
        let mut source = File::open(master)?;
        loop {
            let mut file_name = name.to_owned();
            file_name.push(format!("-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
            let path = tmp.join(file_name);
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            match options.open(&path) {
                Ok(mut file) => {
                    // Constructed first, so a failed copy is removed by Drop.
                    let copy = Self(path);
                    io::copy(&mut source, &mut file)?;
                    return Ok(copy);
                }
                // Left by an earlier process that start-up cleanup has not removed yet.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Creates `dir` (and missing parents) with mode 0700. An existing one must be a real folder, not a
/// symlink, owned by this user; it is set to 0700 before anything is written into it. Shared with
/// rd-app's account store.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    let metadata = fs::symlink_metadata(dir)?;
    if !metadata.is_dir() {
        return Err(io::Error::other(
            "the accounts folder is a symlink or not a folder",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: getuid has no preconditions and never fails.
        if metadata.uid() != unsafe { libc::getuid() } {
            return Err(io::Error::other(
                "the accounts folder belongs to another user",
            ));
        }
        if metadata.mode() & 0o777 != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Runs `attempt` (one yt-dlp run with the given cookie arguments, returning its result and raw
/// stderr) as Q-327 says. `remembered` is an account the link needed before: it is used at once,
/// and a run that fails because of it is repeated once without cookies (R8).
pub(crate) async fn run_with_cookies<T, E, F, Fut>(
    sources: &[CookieSource],
    url: &Url,
    remembered: Option<AccountId>,
    attempt: F,
) -> (Result<T, E>, Option<AccountUse>)
where
    F: Fn(Vec<OsString>) -> Fut,
    Fut: Future<Output = (Result<T, E>, Vec<u8>)>,
{
    let mut usable = sources.iter().filter(|source| source.covers(url));
    if let Some(source) = remembered.and_then(|id| usable.clone().find(|s| s.account == id)) {
        return match run_with(source, &attempt).await {
            (Some(result), account_use) if worked(&result, account_use) => {
                (result, Some(account_use))
            }
            (_, account_use) => (attempt(Vec::new()).await.0, Some(account_use)),
        };
    }
    let (first, stderr) = attempt(Vec::new()).await;
    if first.is_ok() || !needs_login(&String::from_utf8_lossy(&stderr)) {
        return (first, None);
    }
    let Some(source) = usable.next() else {
        return (first, None);
    };
    match run_with(source, &attempt).await {
        (Some(retry), account_use) if worked(&retry, account_use) => (retry, Some(account_use)),
        // The first run's "login needed" says more than the retry's cookie error.
        (_, account_use) => (first, Some(account_use)),
    }
}

/// A result to keep: a success (even with rejected cookies), or a failure the account did not cause.
fn worked<T, E>(result: &Result<T, E>, account_use: AccountUse) -> bool {
    result.is_ok() || matches!(account_use, AccountUse::Used(_))
}

/// One run with `source`; no result when its cookie file cannot be copied.
async fn run_with<T, E, F, Fut>(
    source: &CookieSource,
    attempt: &F,
) -> (Option<Result<T, E>>, AccountUse)
where
    F: Fn(Vec<OsString>) -> Fut,
    Fut: Future<Output = (Result<T, E>, Vec<u8>)>,
{
    let Ok(cookies) = source.prepare() else {
        return (None, failed(source, CookieProblem::Unreadable));
    };
    let (result, stderr) = attempt(cookies.args.clone()).await;
    drop(cookies);
    let account_use = match cookie_problem(&String::from_utf8_lossy(&stderr), result.is_err()) {
        Some(problem) => failed(source, problem),
        None => AccountUse::Used(source.account),
    };
    (Some(result), account_use)
}

fn failed(source: &CookieSource, problem: CookieProblem) -> AccountUse {
    AccountUse::Failed {
        account: source.account,
        problem,
    }
}

/// Y1 (yt-dlp 2026.11.23): sign-in reasons get the authentication hint appended; login-only
/// extractors say "Login details are needed"; members-only videos carry YouTube's own reason.
pub(crate) fn needs_login(stderr: &str) -> bool {
    stderr
        .lines()
        .filter(|line| line.starts_with("ERROR:"))
        .map(str::to_lowercase)
        .any(|line| {
            (line.contains("sign in")
                && line.contains("--cookies-from-browser or --cookies for the authentication"))
                || line.contains("login details are needed")
                || line.contains("members-only content")
        })
}

/// Y1 wording of cookie read and rejection problems (warnings and errors), line by line. A failed
/// run with any other cookie `ERROR:` line never counts as a working account.
pub(crate) fn cookie_problem(stderr: &str, run_failed: bool) -> Option<CookieProblem> {
    let lines: Vec<String> = stderr.lines().map(str::to_lowercase).collect();
    let any = |matches: &dyn Fn(&str) -> bool| lines.iter().any(|line| matches(line));
    if any(&|line| line.contains("account cookies are no longer valid")) {
        Some(CookieProblem::Rejected)
    } else if any(&|line| {
        line.contains("cannot decrypt") || line.contains("find-generic-password failed")
    }) {
        Some(CookieProblem::CannotDecrypt)
    } else if any(&|line| {
        line.contains("cookies database")
            && (line.contains("not found") || line.contains("could not find"))
    }) {
        Some(CookieProblem::NotFound)
    } else if any(&|line| {
        // Safari without Full Disk Access names its Cookies.binarycookies; a bare EPERM may be the download folder.
        line.contains("operation not permitted") && line.contains("cookie")
            || line.contains("failed to load cookies")
            || line.contains("does not look like a netscape format cookies file")
            || line.contains("cookies file must be netscape formatted")
    }) {
        Some(CookieProblem::Unreadable)
    } else if !run_failed {
        None
    } else if needs_login(stderr) {
        Some(CookieProblem::NotSignedIn)
    } else if any(&|line| line.starts_with("error:") && line.contains("cookie")) {
        Some(CookieProblem::Unreadable)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn youtube() -> &'static Site {
        Site::by_key("youtube").unwrap()
    }

    #[test]
    fn profiles_that_could_change_the_argument_are_refused() {
        let browser = |profile: &str| {
            CookieSource::browser(
                AccountId::generate(),
                youtube(),
                Browser::Chrome,
                Some(profile.to_owned()),
            )
        };
        for bad in ["-v", "a:b", "a+gnome", "../x", "a\nb", ""] {
            assert_eq!(browser(bad).err(), Some(InvalidBrowser::Profile), "{bad:?}");
        }
        assert!(browser("Profile 1").is_ok());
        assert_eq!(
            CookieSource::browser(
                AccountId::generate(),
                youtube(),
                Browser::Unknown("opera".to_owned()),
                None
            )
            .err(),
            Some(InvalidBrowser::Unknown)
        );
        assert!(browser("Default-2").is_ok());
    }

    #[test]
    fn login_and_cookie_texts_from_y1_are_recognised() {
        let hint = "Use --cookies-from-browser or --cookies for the authentication. See ...";
        assert!(needs_login(&format!(
            "ERROR: [youtube] x: Sign in to confirm your age. {hint}"
        )));
        assert!(needs_login(
            "ERROR: [youtube:history] Login details are needed to download this content."
        ));
        assert!(needs_login(
            "ERROR: [youtube] x: Join this channel to get access to members-only content"
        ));
        assert!(!needs_login("ERROR: [youtube] x: Sign in to see more"));
        assert!(!needs_login("ERROR: [youtube] x: Video unavailable"));

        let cases = [
            (
                "WARNING: [youtube] The provided YouTube account cookies are no longer valid.",
                Some(CookieProblem::Rejected),
            ),
            (
                "WARNING: cannot decrypt v10 cookies: no key found",
                Some(CookieProblem::CannotDecrypt),
            ),
            (
                "ERROR: could not find firefox cookies database in '/x'",
                Some(CookieProblem::NotFound),
            ),
            (
                "ERROR: custom safari cookies database not found",
                Some(CookieProblem::NotFound),
            ),
            (
                "ERROR: [Errno 1] Operation not permitted: '/x/Cookies/Cookies.binarycookies'",
                Some(CookieProblem::Unreadable),
            ),
            (
                "ERROR: '/x/tmp/a-0' does not look like a Netscape format cookies file",
                Some(CookieProblem::Unreadable),
            ),
            (
                "ERROR: Cookies file must be Netscape formatted, not JSON",
                Some(CookieProblem::Unreadable),
            ),
            (
                "ERROR: failed to load cookies",
                Some(CookieProblem::Unreadable),
            ),
            (
                "ERROR: some new cookie read failure",
                Some(CookieProblem::Unreadable),
            ),
            (
                "ERROR: unable to open for writing: [Errno 1] Operation not permitted: '/x/v.mp4'",
                None,
            ),
            (
                "WARNING: custom safari cookies database\nWARNING: file not found",
                None,
            ),
            ("ERROR: Requested format is not available", None),
        ];
        for (stderr, expected) in cases {
            assert_eq!(cookie_problem(stderr, true), expected, "{stderr}");
        }
    }
}
