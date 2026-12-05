use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use rd_core::plugin::DownloadError;
use tokio::process::Command;

/// Demuxers allowed for downloaded data. Keeps ffmpeg from following playlists (hls, concat, …)
/// that a server could hide in a segment to make it read local files or other URLs.
const INPUT_FORMATS: &str = "mpegts,mov,mp4,m4a,3gp,3g2,mj2,aac,mp3";

const STDERR_TAIL: usize = 1024;

const PROGRAM: &str = if cfg!(windows) {
    "ffmpeg.exe"
} else {
    "ffmpeg"
};

/// The external ffmpeg binary (02 B7, Q3). Runs with argument arrays only, never through a shell.
#[derive(Debug, Clone)]
pub struct Ffmpeg {
    program: PathBuf,
}

impl Ffmpeg {
    /// The configured path if set, else `ffmpeg` from `PATH` or the Homebrew folders.
    pub fn locate(configured: Option<&Path>) -> Result<Self, DownloadError> {
        let found = match configured {
            Some(path) => path.is_file().then(|| path.to_path_buf()),
            // GUI apps get a minimal PATH, so the Homebrew folders are tried after it.
            None => std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
                .map(|dir| dir.join(PROGRAM))
                .find(|candidate| candidate.is_file()),
        };
        found
            .map(|program| Self { program })
            .ok_or(DownloadError::FfmpegMissing)
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Copies the video and audio streams of `input` (the audio from `audio` instead, if given) into an
    /// mp4 file at `output` (overwritten), without re-encoding. Data streams (timed ID3, SCTE-35) and
    /// subtitles are dropped: mp4 cannot hold them as copied.
    pub async fn remux_to_mp4(
        &self,
        input: &Path,
        audio: Option<&Path>,
        output: &Path,
    ) -> Result<(), DownloadError> {
        let mut command = Command::new(&self.program);
        command
            .args(["-hide_banner", "-nostdin", "-loglevel", "error"])
            .args([
                "-protocol_whitelist",
                "file",
                "-format_whitelist",
                INPUT_FORMATS,
            ])
            .arg("-i")
            .arg(file_url(input));
        let audio_map = match audio {
            Some(audio) => {
                command.arg("-i").arg(file_url(audio));
                "1:a?"
            }
            None => "0:a?",
        };
        let result = command
            .args(["-map", "0:v?", "-map", audio_map, "-dn", "-c", "copy"])
            .args(["-f", "mp4", "-y"])
            .arg(file_url(output))
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await;
        let output = match result {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(DownloadError::FfmpegMissing);
            }
            Err(error) => return Err(DownloadError::Io(error)),
        };
        if output.status.success() {
            return Ok(());
        }
        // The last lines say what went wrong; a broken file can make ffmpeg log megabytes before them.
        let tail = &output.stderr[output.stderr.len().saturating_sub(STDERR_TAIL)..];
        Err(DownloadError::Ffmpeg(format!(
            "{}: {}",
            output.status,
            String::from_utf8_lossy(tail).trim()
        )))
    }
}

/// `file:` forces the file protocol, so a name starting with `-` or looking like a URL stays a path.
fn file_url(path: &Path) -> OsString {
    let mut url = OsString::from("file:");
    url.push(path);
    url
}
