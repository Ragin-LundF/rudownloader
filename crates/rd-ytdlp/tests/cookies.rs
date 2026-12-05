#![cfg(test)]
#![cfg(unix)]
//! Accounts for yt-dlp (04 Y3) against a fake `yt-dlp` shell script: which run gets which cookie
//! arguments, the per-run cookie-file copy, and what the caller learns about the account.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rd_core::plugin::{DownloadCtx, DownloadError, ExtractError, ResolveCtx};
use rd_core::{AccountId, Browser, FileExistsPolicy, Settings, Site, Transfer};
use rd_ytdlp::{AccountUse, CookieProblem, CookieSource, YtDlp, YtDlpDownloader, YtDlpExtractor};
use url::Url;

const MARKER: &str = "SECRETMARKER4711";
const LOGIN_NEEDED: &str = "ERROR: [youtube] abc: Sign in to confirm your age. This video may be \
inappropriate for some users. Use --cookies-from-browser or --cookies for the authentication.";

/// Logs every call's arguments to `calls` (one block per call), sets `$cookies` to the value after
/// `--cookies` or `--cookies-from-browser` (empty without), then runs `body`.
async fn fake(dir: &Path, body: &str) -> YtDlp {
    let path = dir.join("yt-dlp");
    let script = format!(
        r#"#!/bin/sh
case " $* " in *" --version "*) echo 2026.01.01; exit 0;; esac
dir="$(dirname "$0")"
printf '%s\n' "$@" >> "$dir/calls"
echo "--end--" >> "$dir/calls"
cookies=""; prev=""
for a in "$@"; do
  case "$prev" in --cookies|--cookies-from-browser) cookies="$a";; esac
  prev="$a"
done
{body}"#
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    YtDlp::discover(Some(&path), Path::new("/nonexistent"))
        .await
        .unwrap()
}

fn calls(dir: &Path) -> Vec<Vec<String>> {
    let text = std::fs::read_to_string(dir.join("calls")).unwrap();
    text.split_terminator("--end--\n")
        .map(|call| call.lines().map(str::to_owned).collect())
        .collect()
}

fn has_cookie_args(call: &[String]) -> bool {
    call.iter()
        .any(|arg| arg == "--cookies" || arg == "--cookies-from-browser")
}

fn youtube() -> &'static Site {
    Site::by_key("youtube").unwrap()
}

fn chrome(account: AccountId) -> CookieSource {
    CookieSource::browser(
        account,
        youtube(),
        Browser::Chrome,
        Some("Profile 1".to_owned()),
    )
    .unwrap()
}

/// A master cookies.txt in `<dir>/accounts`, like rd-app's store keeps it.
fn master_file(dir: &Path) -> PathBuf {
    let accounts = dir.join("accounts");
    std::fs::create_dir(&accounts).unwrap();
    let master = accounts.join("a.cookies.txt");
    std::fs::write(
        &master,
        format!(
            "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tLOGIN_INFO\t{MARKER}\n"
        ),
    )
    .unwrap();
    master
}

fn resolve_ctx() -> ResolveCtx {
    ResolveCtx {
        settings: Arc::new(Settings::default()),
        depth: 0,
        scan_depth: 1,
    }
}

fn video_json(dir: &Path) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/video.json");
    std::fs::copy(fixture, dir.join("video.json")).unwrap();
}

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

/// Succeeds only with cookies; signed out it needs a login.
fn login_gate() -> String {
    format!(
        r#"[ -n "$cookies" ] && cat "$dir/video.json" && exit 0
echo '{LOGIN_NEEDED}' >&2; exit 1
"#
    )
}

#[tokio::test]
async fn login_needed_is_retried_once_with_the_browser_account() {
    let tool = tempfile::tempdir().unwrap();
    video_json(tool.path());
    let account = AccountId::generate();
    let extractor = YtDlpExtractor::hosts(fake(tool.path(), &login_gate()).await)
        .with_cookies(vec![chrome(account)]);
    let link = url("https://www.youtube.com/watch?v=abc");

    let (result, used) = extractor.resolve_with_account(&link, &resolve_ctx()).await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(used, Some(AccountUse::Used(account)));
    let calls = calls(tool.path());
    assert_eq!(calls.len(), 2);
    assert!(!has_cookie_args(&calls[0]), "{:?}", calls[0]);
    assert!(calls[0].contains(&"--no-warnings".to_owned()));
    let retry = &calls[1];
    let double_dash = retry.iter().position(|arg| arg == "--").unwrap();
    let cookies = retry
        .windows(2)
        .position(|pair| pair == ["--cookies-from-browser", "chrome:Profile 1"])
        .unwrap();
    assert!(cookies < double_dash, "{retry:?}");
    assert!(!retry.contains(&"--no-warnings".to_owned()), "{retry:?}");
}

#[tokio::test]
async fn a_host_outside_the_accounts_site_never_gets_cookies() {
    let tool = tempfile::tempdir().unwrap();
    let extractor = YtDlpExtractor::hosts(fake(tool.path(), &login_gate()).await)
        .with_cookies(vec![chrome(AccountId::generate())]);

    let (result, used) = extractor
        .resolve_with_account(&url("https://vimeo.com/1"), &resolve_ctx())
        .await;

    assert!(
        matches!(result, Err(ExtractError::NeedsLogin)),
        "{result:?}"
    );
    assert_eq!(used, None);
    assert_eq!(calls(tool.path()).len(), 1);
}

#[tokio::test]
async fn other_errors_are_not_retried() {
    let tool = tempfile::tempdir().unwrap();
    let ytdlp = fake(
        tool.path(),
        "echo 'ERROR: [youtube] abc: Video unavailable' >&2; exit 1\n",
    )
    .await;
    let extractor = YtDlpExtractor::hosts(ytdlp).with_cookies(vec![chrome(AccountId::generate())]);

    let (result, used) = extractor
        .resolve_with_account(&url("https://youtu.be/abc"), &resolve_ctx())
        .await;

    assert!(matches!(result, Err(ExtractError::Offline)), "{result:?}");
    assert_eq!(used, None);
    assert_eq!(calls(tool.path()).len(), 1);
}

#[tokio::test]
async fn a_cookie_problem_on_the_retry_marks_the_account_failed() {
    let tool = tempfile::tempdir().unwrap();
    // Rotated cookies: yt-dlp warns and the video still needs a login.
    let ytdlp = fake(
        tool.path(),
        &format!(
            r#"[ -n "$cookies" ] && echo 'WARNING: [youtube] The provided YouTube account cookies are no longer valid. They have likely been rotated in the browser' >&2
echo '{LOGIN_NEEDED}' >&2; exit 1
"#
        ),
    )
    .await;
    let account = AccountId::generate();
    let extractor = YtDlpExtractor::hosts(ytdlp).with_cookies(vec![chrome(account)]);

    let (result, used) = extractor
        .resolve_with_account(&url("https://youtu.be/abc"), &resolve_ctx())
        .await;

    assert!(
        matches!(result, Err(ExtractError::NeedsLogin)),
        "{result:?}"
    );
    assert_eq!(
        used,
        Some(AccountUse::Failed {
            account,
            problem: CookieProblem::Rejected
        })
    );
    assert_eq!(calls(tool.path()).len(), 2);
}

#[tokio::test]
async fn a_file_account_gets_a_private_copy_that_is_removed_after_the_run() {
    let tool = tempfile::tempdir().unwrap();
    video_json(tool.path());
    let data = tempfile::tempdir().unwrap();
    let master = master_file(data.path());
    let account = AccountId::generate();
    let ytdlp = fake(
        tool.path(),
        &format!(
            r#"if [ -n "$cookies" ]; then
  echo "$cookies" > "$dir/copy"
  (stat -f %Lp "$cookies" 2>/dev/null || stat -c %a "$cookies") > "$dir/mode"
  cp "$cookies" "$dir/content"
  echo 'rewritten by yt-dlp' > "$cookies"
fi
{}"#,
            login_gate()
        ),
    )
    .await;
    let extractor = YtDlpExtractor::hosts(ytdlp).with_cookies(vec![CookieSource::file(
        account,
        youtube(),
        master.clone(),
    )]);

    let (result, used) = extractor
        .resolve_with_account(&url("https://youtu.be/abc"), &resolve_ctx())
        .await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(used, Some(AccountUse::Used(account)));
    let copy = PathBuf::from(
        std::fs::read_to_string(tool.path().join("copy"))
            .unwrap()
            .trim(),
    );
    assert_eq!(
        copy.parent(),
        Some(data.path().join("accounts/tmp").as_path())
    );
    assert_eq!(
        std::fs::read_to_string(tool.path().join("mode"))
            .unwrap()
            .trim(),
        "600"
    );
    assert!(
        std::fs::read_to_string(tool.path().join("content"))
            .unwrap()
            .contains(MARKER)
    );
    assert!(!copy.exists(), "the copy outlived the run");
    assert!(std::fs::read_to_string(&master).unwrap().contains(MARKER));
    let tmp = std::fs::metadata(data.path().join("accounts/tmp")).unwrap();
    assert_eq!(tmp.permissions().mode() & 0o777, 0o700);
}

#[tokio::test]
async fn cancelling_a_run_removes_the_cookie_copy() {
    let tool = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let master = master_file(data.path());
    let ytdlp = fake(
        tool.path(),
        &format!(
            r#"[ -n "$cookies" ] && echo "$cookies" > "$dir/copy" && sleep 30
echo '{LOGIN_NEEDED}' >&2; exit 1
"#
        ),
    )
    .await;
    let extractor = YtDlpExtractor::hosts(ytdlp).with_cookies(vec![CookieSource::file(
        AccountId::generate(),
        youtube(),
        master,
    )]);
    let link = url("https://youtu.be/abc");
    let ctx = resolve_ctx();
    let copy_file = tool.path().join("copy");

    let mut resolve = Box::pin(extractor.resolve_with_account(&link, &ctx));
    let started = async {
        while !std::fs::read_to_string(&copy_file).is_ok_and(|text| text.ends_with('\n')) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        done = &mut resolve => panic!("resolve ended: {done:?}"),
        waited = tokio::time::timeout(Duration::from_secs(10), started) => waited.unwrap(),
    }
    let copy = PathBuf::from(std::fs::read_to_string(&copy_file).unwrap().trim());
    assert!(copy.exists());
    drop(resolve);

    assert!(!copy.exists(), "the copy outlived the cancelled run");
}

fn download_ctx(part_path: PathBuf) -> DownloadCtx {
    DownloadCtx {
        headers: Vec::new(),
        part_path,
        state: Arc::new(Mutex::new(None)),
        downloaded: Arc::new(AtomicU64::new(0)),
        expected_size: None,
    }
}

fn transfer() -> Transfer {
    Transfer::YtDlp {
        url: url("https://www.youtube.com/watch?v=abc"),
        format: "18".to_owned(),
    }
}

#[tokio::test]
async fn a_remembered_account_is_used_from_the_first_download_run() {
    let tool = tempfile::tempdir().unwrap();
    let ytdlp = fake(
        tool.path(),
        r#"prev=""; for a in "$@"; do [ "$prev" = "-o" ] && out="$a"; prev="$a"; done
file=$(printf '%s' "$out" | sed 's/%(ext)s/mp4/')
printf 'data' > "$file"
echo "rdpath $file"
"#,
    )
    .await;
    let account = AccountId::generate();
    let downloader = YtDlpDownloader::new(ytdlp, FileExistsPolicy::Rename, None)
        .with_cookies(vec![chrome(account)]);
    let downloads = tempfile::tempdir().unwrap();
    let ctx = download_ctx(downloads.path().join("Clip.mp4.part"));

    let (result, used) = downloader
        .download_with_account(&transfer(), &ctx, Some(account))
        .await;

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(used, Some(AccountUse::Used(account)));
    let calls = calls(tool.path());
    assert_eq!(calls.len(), 1);
    assert!(has_cookie_args(&calls[0]), "{:?}", calls[0]);
}

#[tokio::test]
async fn cookie_file_lines_echoed_by_yt_dlp_never_reach_the_error_text() {
    let tool = tempfile::tempdir().unwrap();
    let ytdlp = fake(
        tool.path(),
        &format!(
            r#"if [ -n "$cookies" ]; then
  echo "WARNING: skipping cookie file entry due to invalid length 1: '{MARKER}'" >&2
  echo 'ERROR: Requested format is not available' >&2; exit 1
fi
echo '{LOGIN_NEEDED}' >&2; exit 1
"#
        ),
    )
    .await;
    let account = AccountId::generate();
    let downloader = YtDlpDownloader::new(ytdlp, FileExistsPolicy::Rename, None)
        .with_cookies(vec![chrome(account)]);
    let downloads = tempfile::tempdir().unwrap();
    let ctx = download_ctx(downloads.path().join("Clip.mp4.part"));

    let (result, used) = downloader
        .download_with_account(&transfer(), &ctx, None)
        .await;

    assert_eq!(used, Some(AccountUse::Used(account)));
    match result {
        Err(DownloadError::Network(message)) => {
            assert!(
                message.contains("Requested format is not available"),
                "{message}"
            );
            assert!(!message.contains(MARKER), "{message}");
        }
        other => panic!("expected a yt-dlp error: {other:?}"),
    }
    assert_eq!(calls(tool.path()).len(), 2);
}
