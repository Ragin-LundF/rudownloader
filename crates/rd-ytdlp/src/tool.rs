use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use tokio::process::{Child, Command};

const PROGRAM: &str = if cfg!(windows) {
    "yt-dlp.exe"
} else {
    "yt-dlp"
};

const DENO: &str = if cfg!(windows) { "deno.exe" } else { "deno" };

/// Bytes of stderr kept for error messages.
pub(crate) const STDERR_TAIL: usize = 2048;

#[derive(Debug, thiserror::Error)]
pub enum YtDlpError {
    #[error("yt-dlp is not installed")]
    NotInstalled,
    #[error("yt-dlp failed: {0}")]
    Failed(String),
}

/// An installed yt-dlp binary (02 B8). Runs with argument arrays only, never through a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YtDlp {
    program: PathBuf,
    version: String,
}

impl YtDlp {
    /// The configured path if set (only that one), else `yt-dlp` from `PATH` or the Homebrew folders, else
    /// the app-managed copy at `managed` (02 B8); checked by running `--version`.
    /// `NotInstalled` is the normal state without yt-dlp: the app then works without the backend (R9).
    pub async fn discover(configured: Option<&Path>, managed: &Path) -> Result<Self, YtDlpError> {
        let program = find_program(PROGRAM, configured, search_dirs(), Some(managed))
            .ok_or(YtDlpError::NotInstalled)?;
        let mut tool = Self::expected_at(program);
        let output = tool
            .run(["--version"])
            .await
            .map_err(|_| YtDlpError::NotInstalled)?;
        tool.version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        Ok(tool)
    }

    /// A binary that may not exist yet (the managed copy before it is installed): every run fails with
    /// `NotInstalled` until it does, then works without a new handle. The version stays empty.
    pub fn expected_at(program: PathBuf) -> Self {
        Self {
            program,
            version: String::new(),
        }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Runs `yt-dlp -U` (works for the standalone binary; package-manager installs refuse) and returns
    /// what it printed.
    pub async fn update(&self) -> Result<String, YtDlpError> {
        let output = self.run(["-U"]).await?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    /// A command with the options every call needs; `--ignore-config` keeps user config files from
    /// changing the output we parse. A run with `cookies` keeps yt-dlp's warnings: the cookie
    /// problems are only warnings (04 Y1); [`stderr_tail`] keeps them out of what is shown.
    pub(crate) fn command(&self, cookies: &[OsString]) -> Command {
        let mut command = Command::new(&self.program);
        command.arg("--ignore-config");
        if cookies.is_empty() {
            command.arg("--no-warnings");
        }
        command
            .args(cookies)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        // Own process group, so `ProcessGroup` can also stop ffmpeg and PyInstaller's child process.
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    /// Runs to the end; a non-zero exit becomes `Failed` with the stderr tail.
    pub(crate) async fn run<I, S>(&self, args: I) -> Result<Output, YtDlpError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let output = self.output(&[], args).await?;
        if output.status.success() {
            return Ok(output);
        }
        Err(YtDlpError::Failed(stderr_tail(&output.stderr)))
    }

    /// Runs to the end whatever the exit status; `Err` only when yt-dlp cannot run.
    pub(crate) async fn output<I, S>(
        &self,
        cookies: &[OsString],
        args: I,
    ) -> Result<Output, YtDlpError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let child = self
            .command(cookies)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => YtDlpError::NotInstalled,
                _ => YtDlpError::Failed(error.to_string()),
            })?;
        let _group = ProcessGroup::of(&child);
        child
            .wait_with_output()
            .await
            .map_err(|error| YtDlpError::Failed(error.to_string()))
    }
}

/// `PATH`, then the Homebrew folders: GUI apps get a minimal `PATH`.
fn search_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
        .collect()
}

/// The configured file if set (even when it is missing: an explicit choice is never replaced), else
/// the first `program` in `dirs`, else `fallback`.
fn find_program(
    program: &str,
    configured: Option<&Path>,
    dirs: impl IntoIterator<Item = PathBuf>,
    fallback: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = configured {
        return path.is_file().then(|| path.to_path_buf());
    }
    dirs.into_iter()
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .or_else(|| {
            fallback
                .filter(|path| path.is_file())
                .map(Path::to_path_buf)
        })
}

/// The version of the `deno` JS runtime yt-dlp needs for full YouTube support (02 B8), found like
/// yt-dlp; `None` when missing or not runnable.
pub async fn deno_version() -> Option<String> {
    let program = find_program(DENO, None, search_dirs(), None)?;
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    // First line: `deno 2.5.6 (stable, release, aarch64-apple-darwin)`.
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.lines().next()?.split_whitespace().nth(1)?;
    output.status.success().then(|| version.to_owned())
}

/// The end of stderr without `WARNING:` lines, which can echo cookie-file lines verbatim
/// (`skipping cookie file entry ...: '<line>'`, 04 Y1); only runs with cookies print warnings.
pub(crate) fn stderr_tail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let shown: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with("WARNING:"))
        .collect();
    let shown = shown.join("\n");
    let start = shown.ceil_char_boundary(shown.len().saturating_sub(STDERR_TAIL));
    shown[start..].trim().to_owned()
}

/// Kills the whole process group of a child from [`YtDlp::command`] when dropped (also on cancel):
/// `kill_on_drop` alone stops only yt-dlp itself, not the ffmpeg it started.
pub(crate) struct ProcessGroup(Option<u32>);

impl ProcessGroup {
    pub(crate) fn of(child: &Child) -> Self {
        Self(child.id())
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.0.and_then(|id| libc::pid_t::try_from(id).ok()) {
            // SAFETY: killpg takes plain integers; an already empty group only yields ESRCH.
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        path.to_path_buf()
    }

    #[test]
    fn discovery_order_is_configured_then_search_dirs_then_managed() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("first"), dir.path().join("second"));
        let managed = touch(&dir.path().join("tools/yt-dlp"));
        let configured = touch(&dir.path().join("own/yt-dlp"));
        let dirs = || [first.clone(), second.clone()];
        let find =
            |configured: Option<&Path>| find_program("yt-dlp", configured, dirs(), Some(&managed));

        assert_eq!(find(None), Some(managed.clone()));
        let in_second = touch(&second.join("yt-dlp"));
        assert_eq!(find(None), Some(in_second));
        let in_first = touch(&first.join("yt-dlp"));
        assert_eq!(find(None), Some(in_first));
        assert_eq!(find(Some(&configured)), Some(configured.clone()));
        // A configured path that is gone is not silently replaced by another binary.
        assert_eq!(find(Some(&dir.path().join("gone"))), None);
    }
}
