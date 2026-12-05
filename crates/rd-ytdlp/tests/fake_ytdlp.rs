#![cfg(test)]
#![cfg(unix)]
//! Runs the backend against a fake `yt-dlp` shell script.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rd_core::plugin::{
    DownloadCtx, DownloadError, DownloadOutcome, Downloader, ExtractError, Extractor, ResolveCtx,
};
use rd_core::{FileExistsPolicy, Resolved, Settings, Transfer};
use rd_net::RateLimiter;
use rd_ytdlp::{YtDlp, YtDlpDownloader, YtDlpError, YtDlpExtractor};
use url::Url;

const VERSION_CHECK: &str = r#"case " $* " in *" --version "*) echo 2026.01.01; exit 0;; esac
printf '%s\n' "$@" > "$(dirname "$0")/args"
"#;

/// Writes an executable `yt-dlp` script into `dir` that answers `--version` and logs its arguments.
async fn fake(dir: &Path, body: &str) -> YtDlp {
    let path = dir.join("yt-dlp");
    std::fs::write(&path, format!("#!/bin/sh\n{VERSION_CHECK}{body}")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    YtDlp::discover(Some(&path), Path::new("/nonexistent"))
        .await
        .unwrap()
}

fn args(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("args"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn ctx(part_path: PathBuf) -> DownloadCtx {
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
        url: Url::parse("https://www.youtube.com/watch?v=abc").unwrap(),
        format: "137+140".to_owned(),
        account: None,
    }
}

#[tokio::test]
async fn missing_binary_is_not_installed() {
    let dir = tempfile::tempdir().unwrap();
    let missing =
        YtDlp::discover(Some(&dir.path().join("yt-dlp")), Path::new("/nonexistent")).await;
    assert!(matches!(missing, Err(YtDlpError::NotInstalled)));

    let broken = dir.path().join("broken");
    std::fs::write(&broken, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o755)).unwrap();
    let broken = YtDlp::discover(Some(&broken), Path::new("/nonexistent")).await;
    assert!(matches!(broken, Err(YtDlpError::NotInstalled)));
}

#[tokio::test]
async fn delegated_download_reports_progress_and_the_final_file() {
    let tool = tempfile::tempdir().unwrap();
    let ytdlp = fake(
        tool.path(),
        r#"prev=""; for a in "$@"; do [ "$prev" = "-o" ] && out="$a"; prev="$a"; done
file=$(printf '%s' "$out" | sed 's/%(ext)s/webm/')
echo "rdprog downloading 400"
echo "rdprog finished 1000"
echo "[Merger] Merging formats"
echo "rdprog finished 500"
printf 'data' > "$file"
echo "rdpath $file"
"#,
    )
    .await;
    assert_eq!(ytdlp.version(), "2026.01.01");
    let downloads = tempfile::tempdir().unwrap();
    let downloader = YtDlpDownloader::new(
        ytdlp,
        FileExistsPolicy::Rename,
        Some(PathBuf::from("/opt/ffmpeg")),
    )
    .with_rate_limiter(Arc::new(RateLimiter::new(2048)));
    let ctx = ctx(downloads.path().join("Clip.mp4.part"));

    let outcome = downloader.download(&transfer(), &ctx).await.unwrap();

    let expected = downloads.path().join("Clip.webm");
    assert_eq!(
        outcome,
        DownloadOutcome::Completed {
            path: expected.clone()
        }
    );
    assert_eq!(std::fs::read(&expected).unwrap(), b"data");
    assert_eq!(ctx.downloaded.load(Ordering::Relaxed), 1500);
    assert!(!downloads.path().join("Clip.mp4.ytdlp").exists());
    let args = args(tool.path());
    for pair in [
        ["-f", "137+140"],
        ["-r", "2048"],
        ["--ffmpeg-location", "/opt/ffmpeg"],
    ] {
        assert!(args.windows(2).any(|w| w == pair), "{pair:?} in {args:?}");
    }
    assert!(args.iter().any(|arg| arg == "--abort-on-error"), "{args:?}");
    assert_eq!(
        args[args.len() - 2..],
        ["--", "https://www.youtube.com/watch?v=abc"]
    );
}

#[tokio::test]
async fn skip_policy_keeps_an_existing_file_without_running_yt_dlp() {
    let tool = tempfile::tempdir().unwrap();
    let ytdlp = fake(tool.path(), "exit 1\n").await;
    let downloads = tempfile::tempdir().unwrap();
    let existing = downloads.path().join("Clip.mp4");
    std::fs::write(&existing, b"old").unwrap();
    let downloader = YtDlpDownloader::new(ytdlp, FileExistsPolicy::Skip, None);

    let outcome = downloader
        .download(&transfer(), &ctx(downloads.path().join("Clip.mp4.part")))
        .await
        .unwrap();

    assert_eq!(outcome, DownloadOutcome::Skipped { path: existing });
    assert!(!tool.path().join("args").exists());
}

#[tokio::test]
async fn a_reported_file_outside_the_work_folder_is_rejected() {
    let tool = tempfile::tempdir().unwrap();
    let ytdlp = fake(
        tool.path(),
        r#"outside="$(dirname "$0")/outside.mp4"
printf 'x' > "$outside"
echo "rdpath $outside"
"#,
    )
    .await;
    let downloads = tempfile::tempdir().unwrap();
    let downloader = YtDlpDownloader::new(ytdlp, FileExistsPolicy::Rename, None);

    let result = downloader
        .download(&transfer(), &ctx(downloads.path().join("Clip.mp4.part")))
        .await;

    assert!(
        matches!(result, Err(DownloadError::Network(_))),
        "{result:?}"
    );
    assert!(tool.path().join("outside.mp4").exists());
    assert!(!downloads.path().join("Clip.mp4").exists());
}

#[tokio::test]
async fn merge_without_ffmpeg_is_ffmpeg_missing() {
    let tool = tempfile::tempdir().unwrap();
    // yt-dlp 2026.11.23's wording with --abort-on-error.
    let ytdlp = fake(
        tool.path(),
        "echo 'ERROR: You have requested merging of multiple formats but ffmpeg is not installed. \
Aborting due to --abort-on-error' >&2\nexit 1\n",
    )
    .await;
    let downloads = tempfile::tempdir().unwrap();
    let downloader = YtDlpDownloader::new(ytdlp, FileExistsPolicy::Rename, None);

    let result = downloader
        .download(&transfer(), &ctx(downloads.path().join("Clip.mp4.part")))
        .await;

    assert!(
        matches!(result, Err(DownloadError::FfmpegMissing)),
        "{result:?}"
    );
}

#[tokio::test]
async fn failed_download_keeps_the_error_text() {
    let tool = tempfile::tempdir().unwrap();
    let ytdlp = fake(
        tool.path(),
        "echo 'ERROR: Requested format is not available' >&2\nexit 1\n",
    )
    .await;
    let downloads = tempfile::tempdir().unwrap();
    let downloader = YtDlpDownloader::new(ytdlp, FileExistsPolicy::Rename, None);

    let result = downloader
        .download(&transfer(), &ctx(downloads.path().join("Clip.mp4.part")))
        .await;

    match result {
        Err(DownloadError::Network(message)) => {
            assert!(
                message.contains("Requested format is not available"),
                "{message}"
            );
        }
        other => panic!("expected a yt-dlp error: {other:?}"),
    }
    // yt-dlp's own `.part` files stay for the next attempt.
    assert!(downloads.path().join("Clip.mp4.ytdlp").is_dir());
}

/// Alive and not a zombie (a killed direct child stays one until tokio reaps it).
fn is_running(pid: &str) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&output.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

#[tokio::test]
async fn dropping_the_download_kills_yt_dlp_and_its_children() {
    let tool = tempfile::tempdir().unwrap();
    let ytdlp = fake(
        tool.path(),
        r#"dir="$(dirname "$0")"
sleep 30 &
echo "$$ $!" > "$dir/pids"
echo "rdprog downloading 400"
sleep 30
"#,
    )
    .await;
    let downloads = tempfile::tempdir().unwrap();
    let downloader = YtDlpDownloader::new(ytdlp, FileExistsPolicy::Rename, None);
    let ctx = ctx(downloads.path().join("Clip.mp4.part"));

    let transfer = transfer();
    let mut download = Box::pin(downloader.download(&transfer, &ctx));
    let progress = async {
        while ctx.downloaded.load(Ordering::Relaxed) != 400 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        result = &mut download => panic!("download ended: {result:?}"),
        waited = tokio::time::timeout(Duration::from_secs(10), progress) => waited.unwrap(),
    }
    assert_eq!(ctx.downloaded.load(Ordering::Relaxed), 400);
    drop(download);

    let pids = std::fs::read_to_string(tool.path().join("pids")).unwrap();
    for pid in pids.split_whitespace() {
        let started = std::time::Instant::now();
        while is_running(pid) {
            assert!(started.elapsed() < Duration::from_secs(5), "{pid} survived");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[tokio::test]
async fn missing_binary_at_resolve_time_is_unsupported() {
    let tool = tempfile::tempdir().unwrap();
    let extractor = YtDlpExtractor::hosts(fake(tool.path(), "").await);
    std::fs::remove_file(tool.path().join("yt-dlp")).unwrap();
    let ctx = ResolveCtx {
        settings: Arc::new(Settings::default()),
        depth: 0,
        scan_depth: 1,
    };

    let result = extractor
        .resolve(&Url::parse("https://youtu.be/a").unwrap(), &ctx)
        .await;

    assert!(
        matches!(result, Err(ExtractError::Unsupported)),
        "{result:?}"
    );
}

#[tokio::test]
async fn extractor_passes_the_url_after_double_dash_and_maps_the_json() {
    let tool = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/video.json");
    std::fs::copy(fixture, tool.path().join("video.json")).unwrap();
    let ytdlp = fake(tool.path(), "cat \"$(dirname \"$0\")/video.json\"\n").await;
    let extractor = YtDlpExtractor::hosts(ytdlp);
    let url = Url::parse("https://youtu.be/jNQXAC9IVRw").unwrap();
    let mut settings = Settings::default();
    let ctx = |settings: &Settings| ResolveCtx {
        settings: Arc::new(settings.clone()),
        depth: 0,
        scan_depth: 1,
    };

    let Resolved::Items(items) = extractor.resolve(&url, &ctx(&settings)).await.unwrap() else {
        panic!("expected an item");
    };
    assert_eq!(items[0].variants.len(), 5);
    assert_eq!(
        args(tool.path())[2..],
        ["-J", "--flat-playlist", "--", url.as_str()]
    );

    settings.ytdlp_enabled = false;
    let disabled = extractor.resolve(&url, &ctx(&settings)).await;
    assert!(matches!(disabled, Err(ExtractError::Unsupported)));
}
