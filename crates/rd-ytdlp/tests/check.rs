#![cfg(test)]
#![cfg(unix)]
//! Check account (04 Y4) against a fake `yt-dlp` script and a fake home folder; no network.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rd_core::{AccountId, Browser, Site};
use rd_ytdlp::{CHECK_TIMEOUT, CheckProblem, CookieProblem, CookieSource, YtDlp, check_account};

type Checked = Result<(), CheckProblem>;

const FOUND: &str = "[debug] [youtube] Found YouTube account cookies";

/// Logs its arguments to `<dir>/args`, then runs `body`.
async fn fake(dir: &Path, body: &str) -> YtDlp {
    let path = dir.join("yt-dlp");
    let script = format!(
        r#"#!/bin/sh
case " $* " in *" --version "*) echo 2026.01.01; exit 0;; esac
printf '%s\n' "$@" > "$(dirname "$0")/args"
{body}"#
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    YtDlp::discover(Some(&path), Path::new("/nonexistent"))
        .await
        .unwrap()
}

fn source(browser: Browser) -> CookieSource {
    CookieSource::browser(
        AccountId::generate(),
        Site::by_key("youtube").unwrap(),
        browser,
        None,
    )
    .unwrap()
}

/// A home folder where Chrome has been opened.
fn chrome_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(
        home.path()
            .join("Library/Application Support/Google/Chrome"),
    )
    .unwrap();
    home
}

async fn check_chrome(body: &str) -> (Checked, PathBuf, tempfile::TempDir) {
    let tool_dir = tempfile::tempdir().unwrap();
    let tool = fake(tool_dir.path(), body).await;
    let home = chrome_home();
    let check = check_account(&tool, &source(Browser::Chrome), home.path(), CHECK_TIMEOUT).await;
    (check, tool_dir.path().join("args"), tool_dir)
}

#[tokio::test]
async fn signed_in_cookies_on_the_probe_are_ok() {
    let (check, args, _dir) = check_chrome(&format!("echo '{FOUND}' >&2; exit 0")).await;

    assert_eq!(check, Ok(()));
    let args = std::fs::read_to_string(args).unwrap();
    let args: Vec<&str> = args.lines().collect();
    assert!(!args.contains(&"--no-warnings"), "{args:?}");
    let tail = &args[args.len() - 9..];
    assert_eq!(
        tail,
        [
            "--cookies-from-browser",
            "chrome",
            "--simulate",
            "--flat-playlist",
            "--playlist-items",
            "1",
            "-v",
            "--",
            ":ythis"
        ]
    );
}

#[tokio::test]
async fn reasons_are_mapped_from_the_y1_texts() {
    let cases = [
        (
            "echo 'ERROR: [youtube:history] Login details are needed to download this content. \
Use --cookies-from-browser or --cookies for the authentication.' >&2; exit 1"
                .to_owned(),
            CheckProblem::Cookies(CookieProblem::NotSignedIn),
        ),
        (
            "exit 0".to_owned(),
            CheckProblem::Cookies(CookieProblem::NotSignedIn),
        ),
        (
            format!(
                "echo '{FOUND}' >&2; echo 'WARNING: [youtube] The provided YouTube account \
cookies are no longer valid. They have likely been rotated in the browser' >&2; exit 0"
            ),
            CheckProblem::Cookies(CookieProblem::Rejected),
        ),
        (
            "echo 'WARNING: find-generic-password failed' >&2; \
echo 'WARNING: cannot decrypt v10 cookies: no key found' >&2; exit 0"
                .to_owned(),
            CheckProblem::Cookies(CookieProblem::CannotDecrypt),
        ),
        (
            r#"echo 'ERROR: could not find chrome cookies database in "/h/Google/Chrome/P 9"' >&2; exit 1"#
                .to_owned(),
            CheckProblem::Cookies(CookieProblem::NotFound),
        ),
        (
            "echo 'ERROR: Unable to download API page: network unreachable' >&2; exit 1".to_owned(),
            CheckProblem::Failed,
        ),
    ];
    for (body, expected) in cases {
        let (check, _, _dir) = check_chrome(&body).await;

        assert_eq!(check, Err(expected), "{body}");
    }
}

#[tokio::test]
async fn a_hanging_yt_dlp_and_its_children_are_stopped_after_the_timeout() {
    let tool_dir = tempfile::tempdir().unwrap();
    let body = r#"sleep 30 & echo $! > "$(dirname "$0")/pid"; wait"#;
    let tool = fake(tool_dir.path(), body).await;
    let home = chrome_home();
    let started = Instant::now();

    let check = check_account(
        &tool,
        &source(Browser::Chrome),
        home.path(),
        Duration::from_millis(300),
    )
    .await;

    assert_eq!(check, Err(CheckProblem::TimedOut));
    assert!(started.elapsed() < Duration::from_secs(10));
    let pid = std::fs::read_to_string(tool_dir.path().join("pid")).unwrap();
    // The killed child stays a zombie until launchd/init reaps it, so `kill -0` may succeed briefly.
    let deadline = Instant::now() + Duration::from_secs(5);
    while is_running(pid.trim()) {
        assert!(Instant::now() < deadline, "yt-dlp's child {pid} still runs");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn is_running(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// The Safari pre-check decides without spawning yt-dlp (no `args` file).
async fn check_safari(home: &Path) -> (Checked, bool) {
    let tool_dir = tempfile::tempdir().unwrap();
    let tool = fake(tool_dir.path(), &format!("echo '{FOUND}' >&2")).await;
    let check = check_account(&tool, &source(Browser::Safari), home, CHECK_TIMEOUT).await;
    (check, tool_dir.path().join("args").exists())
}

#[tokio::test]
async fn safari_without_access_to_its_cookie_file_needs_full_disk_access() {
    let home = tempfile::tempdir().unwrap();
    let container = home
        .path()
        .join("Library/Containers/com.apple.Safari/Data/Library/Cookies");
    std::fs::create_dir_all(&container).unwrap();
    let cookies = container.join("Cookies.binarycookies");
    std::fs::write(&cookies, "x").unwrap();
    // EACCES here; macOS gives EPERM without Full Disk Access: both are PermissionDenied.
    std::fs::set_permissions(&cookies, std::fs::Permissions::from_mode(0o000)).unwrap();

    let (check, spawned) = check_safari(home.path()).await;

    assert_eq!(check, Err(CheckProblem::SafariNeedsFullDiskAccess));
    assert!(!spawned);

    std::fs::set_permissions(&cookies, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (check, spawned) = check_safari(home.path()).await;
    assert_eq!(check, Ok(()));
    assert!(spawned);
}

#[tokio::test]
async fn safari_uses_the_old_cookie_path_first_like_yt_dlp() {
    let home = tempfile::tempdir().unwrap();
    let old = home.path().join("Library/Cookies");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("Cookies.binarycookies"), "x").unwrap();
    let container = home
        .path()
        .join("Library/Containers/com.apple.Safari/Data/Library/Cookies");
    std::fs::create_dir_all(&container).unwrap();
    let unreadable = container.join("Cookies.binarycookies");
    std::fs::write(&unreadable, "x").unwrap();
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

    let (check, spawned) = check_safari(home.path()).await;

    assert_eq!(check, Ok(()));
    assert!(spawned);
}

#[tokio::test]
async fn safari_without_cookie_file_has_no_cookies() {
    let home = tempfile::tempdir().unwrap();

    let (check, spawned) = check_safari(home.path()).await;

    assert_eq!(check, Err(CheckProblem::SafariHasNoCookies));
    assert!(!spawned);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_browser_without_data_folder_is_not_installed() {
    let tool_dir = tempfile::tempdir().unwrap();
    let tool = fake(tool_dir.path(), &format!("echo '{FOUND}' >&2")).await;
    let home = tempfile::tempdir().unwrap();

    let check = check_account(&tool, &source(Browser::Firefox), home.path(), CHECK_TIMEOUT).await;

    assert_eq!(check, Err(CheckProblem::BrowserNotInstalled));
    assert!(!tool_dir.path().join("args").exists());
}
