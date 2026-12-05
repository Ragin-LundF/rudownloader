//! Check account (04 R7, R9-R11): one yt-dlp run with the account on the Y1 probe, after the macOS
//! guards that need no yt-dlp. Only the mapped reason leaves this module: `-v` stderr can hold paths.

use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use rd_core::Browser;

use crate::YtDlp;
use crate::cookies::{CookieProblem, CookieSource, cookie_problem};

/// Opens Privacy & Security > Full Disk Access in System Settings (R10).
pub const FULL_DISK_ACCESS_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

pub const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Y1: `:ythis` fails at once signed out; rejected cookies exit 0 with 0 items, so success also
/// needs the verbose "found cookies" line. No `--no-warnings`: the cookie problems are warnings.
const PROBE: [&str; 7] = [
    "--simulate",
    "--flat-playlist",
    "--playlist-items",
    "1",
    "-v",
    "--",
    ":ythis",
];
const SIGNED_IN: &str = "Found YouTube account cookies";

/// yt-dlp's order (04 Y1): the old path first; current macOS has only the container one.
const SAFARI_COOKIES: [&str; 2] = [
    "Library/Cookies/Cookies.binarycookies",
    "Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckProblem {
    Cookies(CookieProblem),
    /// Reading Safari's cookies needs Full Disk Access for the app ([`FULL_DISK_ACCESS_SETTINGS`]).
    SafariNeedsFullDiskAccess,
    /// No Safari cookie file: Safari is not used yet.
    SafariHasNoCookies,
    /// No data folder: the browser is not installed or was never opened.
    BrowserNotInstalled,
    /// The check took longer than its timeout; yt-dlp was stopped.
    TimedOut,
    /// yt-dlp failed for a reason that is not the account's (e.g. no network).
    Failed,
    /// No yt-dlp yet (it is being installed, or not found); the account was not checked.
    YtDlpMissing,
    /// A browser, source type or site of a newer version: this version cannot use the account.
    UnknownBrowser,
}

/// Checks `source` against its site; `home` is the user's home folder. yt-dlp is killed after
/// `timeout`.
pub async fn check_account(
    tool: &YtDlp,
    source: &CookieSource,
    home: &Path,
    timeout: Duration,
) -> Result<(), CheckProblem> {
    match source.browser_kind() {
        Some(Browser::Safari) => safari_cookies_readable(home)?,
        Some(browser) if cfg!(target_os = "macos") && !browser_installed(browser, home) => {
            return Err(CheckProblem::BrowserNotInstalled);
        }
        _ => {}
    }
    let cookies = source
        .prepare()
        .map_err(|_| CheckProblem::Cookies(CookieProblem::Unreadable))?;
    // Dropping the run on timeout kills yt-dlp's whole process group.
    let output = tokio::time::timeout(timeout, tool.output(&cookies.args, PROBE))
        .await
        .map_err(|_| CheckProblem::TimedOut)?
        .map_err(|_| CheckProblem::Failed)?;
    probe_result(
        output.status.success(),
        &String::from_utf8_lossy(&output.stderr),
    )
}

/// Chrome family: macOS asks for the "<Browser> Safe Storage" keychain password on every read;
/// "Always Allow" avoids further prompts (R9, Q-328).
pub fn uses_keychain(browser: &Browser) -> bool {
    matches!(browser, Browser::Chrome | Browser::Brave | Browser::Edge)
}

/// Whether the browser's data folder (the one yt-dlp reads on macOS) exists under `home`. A
/// browser that was never opened has no cookies either, so its app bundle alone does not count.
pub fn browser_installed(browser: &Browser, home: &Path) -> bool {
    let folder = match browser {
        Browser::Chrome => "Google/Chrome",
        Browser::Brave => "BraveSoftware/Brave-Browser",
        Browser::Edge => "Microsoft Edge",
        Browser::Firefox => "Firefox/Profiles",
        Browser::Safari | Browser::Unknown(_) => return true,
    };
    home.join("Library/Application Support")
        .join(folder)
        .is_dir()
}

/// Opens the first Safari cookie file that exists, read-only: macOS refuses it without Full Disk
/// Access (EPERM; EACCES for plain file modes), and yt-dlp itself gives no clear message for that.
fn safari_cookies_readable(home: &Path) -> Result<(), CheckProblem> {
    for path in SAFARI_COOKIES.map(|relative| home.join(relative)) {
        match File::open(path) {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                return Err(CheckProblem::SafariNeedsFullDiskAccess);
            }
            Err(_) => return Err(CheckProblem::Cookies(CookieProblem::Unreadable)),
        }
    }
    Err(CheckProblem::SafariHasNoCookies)
}

fn probe_result(succeeded: bool, stderr: &str) -> Result<(), CheckProblem> {
    if let Some(problem) = cookie_problem(stderr, !succeeded) {
        return Err(CheckProblem::Cookies(problem));
    }
    if !succeeded {
        return Err(CheckProblem::Failed);
    }
    if !stderr.contains(SIGNED_IN) {
        return Err(CheckProblem::Cookies(CookieProblem::NotSignedIn));
    }
    Ok(())
}
