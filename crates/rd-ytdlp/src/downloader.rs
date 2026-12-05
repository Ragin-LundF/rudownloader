use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use rd_core::plugin::{DownloadCtx, DownloadError, DownloadOutcome, Downloader};
use rd_core::{FileExistsPolicy, Transfer};
use rd_net::RateLimiter;
use rd_net::transfer::place_file;
use tokio::fs;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};

use crate::tool::{ProcessGroup, YtDlp, stderr_tail};

const PROGRESS_PREFIX: &str = "rdprog ";
const PATH_PREFIX: &str = "rdpath ";
/// yt-dlp's wording when a merge needs ffmpeg (checked with yt-dlp 2026.11.23).
const FFMPEG_MISSING: [&str; 2] = ["ffmpeg is not installed", "ffmpeg not found"];
/// One line per progress update: status and bytes of the current file (its total once it is
/// already complete, e.g. after a resume).
const PROGRESS_TEMPLATE: &str =
    "download:rdprog %(progress.status)s %(progress.downloaded_bytes,progress.total_bytes)s";

/// Delegated download (02 B8): yt-dlp downloads and merges the chosen format into a work folder
/// `<name>.ytdlp/` beside the part file, then the result is moved to the target name with the
/// extension yt-dlp chose. yt-dlp's own `.part` files in the work folder make pause/resume work.
///
/// shortcut: always delegated, no native download of plain format URLs (B8 mode 1); add it when
/// non-YouTube hosts with stable https/HLS format URLs matter.
pub struct YtDlpDownloader {
    ytdlp: YtDlp,
    file_exists: FileExistsPolicy,
    ffmpeg_path: Option<PathBuf>,
    limiter: Arc<RateLimiter>,
}

impl YtDlpDownloader {
    /// `ffmpeg_path` is the path from the settings; `None` lets yt-dlp look on `PATH`.
    pub fn new(ytdlp: YtDlp, file_exists: FileExistsPolicy, ffmpeg_path: Option<PathBuf>) -> Self {
        Self {
            ytdlp,
            file_exists,
            ffmpeg_path,
            limiter: Arc::new(RateLimiter::new(0)),
        }
    }

    /// The global speed limit (R18), passed to yt-dlp as `-r` when a download starts.
    /// shortcut: a limit changed while yt-dlp runs applies from the next start, and yt-dlp's bytes
    /// do not count against other downloads; feed its progress into the limiter if that matters.
    pub fn with_rate_limiter(mut self, limiter: Arc<RateLimiter>) -> Self {
        self.limiter = limiter;
        self
    }
}

#[async_trait]
impl Downloader for YtDlpDownloader {
    fn protocol(&self) -> &'static str {
        "yt-dlp"
    }

    /// The part file and yt-dlp's work folder.
    fn cleanup(&self, part_path: &Path) {
        let _ = std::fs::remove_file(part_path);
        let _ = std::fs::remove_dir_all(part_path.with_extension("ytdlp"));
    }

    async fn download(
        &self,
        transfer: &Transfer,
        ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError> {
        let Transfer::YtDlp { url, format } = transfer else {
            return Err(DownloadError::Unsupported(transfer.protocol().to_owned()));
        };
        if ctx.part_path.extension() != Some(OsStr::new("part")) {
            return Err(DownloadError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("part file must end in .part: {}", ctx.part_path.display()),
            )));
        }
        let target = ctx.part_path.with_extension("");
        // shortcut: Skip sees only the planned name (the variant's container); a file yt-dlp would give
        // another extension (e.g. `mkv` for an unusual merge) is not found; check it after the download
        // if that matters.
        if self.file_exists == FileExistsPolicy::Skip && fs::try_exists(&target).await? {
            return Ok(DownloadOutcome::Skipped { path: target });
        }
        let work = ctx.part_path.with_extension("ytdlp");
        fs::create_dir_all(&work).await?;

        let mut command = self.ytdlp.command();
        command
            .arg("-f")
            .arg(format)
            .arg("-o")
            .arg(output_template(&work))
            .args(["--newline", "--progress", "--progress-template"])
            .arg(PROGRESS_TEMPLATE)
            .args(["--print", "after_move:rdpath %(filepath)s", "--no-simulate"])
            .args(["--no-playlist", "--abort-on-error"]);
        let limit = self.limiter.limit();
        if limit > 0 {
            command.arg("-r").arg(limit.to_string());
        }
        if let Some(ffmpeg) = &self.ffmpeg_path {
            command.arg("--ffmpeg-location").arg(ffmpeg);
        }
        let mut child = command
            .arg("--")
            .arg(url.as_str())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let _group = ProcessGroup::of(&child);
        let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(DownloadError::Network(
                "yt-dlp output not captured".to_owned(),
            ));
        };
        let mut errors = Vec::new();
        let (printed, read) =
            tokio::join!(follow_output(stdout, ctx), stderr.read_to_end(&mut errors));
        read?;
        let status = child.wait().await?;
        if !status.success() {
            let message = stderr_tail(&errors);
            if FFMPEG_MISSING.iter().any(|text| message.contains(text)) {
                return Err(DownloadError::FfmpegMissing);
            }
            return Err(DownloadError::Network(format!(
                "yt-dlp {status}: {message}"
            )));
        }
        let finished = printed?
            .filter(|path| path.starts_with(&work) && path.is_file())
            .ok_or_else(|| DownloadError::Network("yt-dlp did not report the file".to_owned()))?;
        let extension = finished.extension().unwrap_or_default();
        let path = place_file(
            self.file_exists,
            &finished,
            &target.with_extension(extension),
        )
        .await?;
        // The file is in place; a work folder left behind only costs disk space.
        let _ = fs::remove_dir_all(&work).await;
        Ok(DownloadOutcome::Completed { path })
    }
}

/// `<work>/media.%(ext)s`, with `%` in the folder escaped so yt-dlp does not read it as a field.
fn output_template(work: &Path) -> OsString {
    let folder = work.as_os_str().to_string_lossy().replace('%', "%%");
    PathBuf::from(folder).join("media.%(ext)s").into_os_string()
}

/// Publishes progress to `ctx.downloaded` and returns the final path yt-dlp printed.
async fn follow_output(
    stdout: impl AsyncRead + Unpin,
    ctx: &DownloadCtx,
) -> std::io::Result<Option<PathBuf>> {
    let mut lines = BufReader::new(stdout).lines();
    let mut progress = Progress::default();
    let mut printed = None;
    while let Some(line) = lines.next_line().await? {
        if let Some(path) = line.strip_prefix(PATH_PREFIX) {
            printed = Some(PathBuf::from(path));
        } else if let Some(downloaded) = progress.update(&line) {
            ctx.downloaded.store(downloaded, Ordering::Relaxed);
        }
    }
    Ok(printed)
}

/// Bytes over all files of a download: a `137+140` format downloads video, then audio.
#[derive(Default)]
struct Progress {
    finished_files: u64,
}

impl Progress {
    /// The total so far for a progress line; `None` for other lines or unknown byte counts.
    fn update(&mut self, line: &str) -> Option<u64> {
        let (status, bytes) = line.strip_prefix(PROGRESS_PREFIX)?.split_once(' ')?;
        let bytes: u64 = bytes.trim().parse().ok()?;
        if status == "finished" {
            self.finished_files += bytes;
            return Some(self.finished_files);
        }
        Some(self.finished_files + bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_adds_up_the_files_of_a_merged_format() {
        let mut progress = Progress::default();
        let totals: Vec<Option<u64>> = [
            "rdprog downloading 1000",
            "rdprog finished 1000",
            "[Merger] Merging formats",
            "rdprog downloading NA",
            "rdprog downloading 50",
            "rdprog finished 200",
        ]
        .into_iter()
        .map(|line| progress.update(line))
        .collect();
        assert_eq!(
            totals,
            [Some(1000), Some(1000), None, None, Some(1050), Some(1200)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn percent_in_the_folder_is_escaped() {
        let template = output_template(Path::new("/dl/100%/a.mp4.ytdlp"));
        assert_eq!(
            template,
            OsString::from("/dl/100%%/a.mp4.ytdlp/media.%(ext)s")
        );
    }
}
