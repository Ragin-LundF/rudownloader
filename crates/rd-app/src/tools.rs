//! External tools (02 B7, B8): what is installed, the daily yt-dlp release check (Q4) and the
//! app-managed yt-dlp install. Jobs run off the core's task and report back to it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rd_core::Settings;
use rd_ytdlp::{Releases, YtDlp, is_newer};

const DAY_SECS: u64 = 24 * 60 * 60;
const DENO_TIMEOUT: Duration = Duration::from_secs(3);

/// What the settings page shows about the external tools (part of the snapshot).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolStatus {
    /// Version of the yt-dlp found (configured path, `PATH`/Homebrew, then the managed copy);
    /// `None` = not installed.
    pub ytdlp: Option<String>,
    /// The yt-dlp found is the app-managed copy: an update downloads it again; any other runs `yt-dlp -U`.
    pub ytdlp_managed: bool,
    /// A newer yt-dlp release than the installed one ("update available `ytdlp` → this").
    pub ytdlp_update: Option<String>,
    /// Version of `deno`, which yt-dlp needs for full YouTube support; `None` = missing.
    pub deno: Option<String>,
    /// The ffmpeg in use; `None` = missing. There is no official macOS build to download and verify, so
    /// the UI asks for `brew install ffmpeg`.
    pub ffmpeg: Option<PathBuf>,
    /// A detection, release check or install is running.
    pub busy: bool,
    /// Why the last install/update or requested check failed; cleared when the next job starts.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Job {
    Detect,
    /// Looks up the latest yt-dlp release; `requested` by the user (a failure is shown) or daily (silent).
    Check {
        requested: bool,
    },
    /// Installs the managed yt-dlp or updates the one found.
    Install,
}

/// Fixed at start-up; changed tool paths in the settings apply after a restart.
/// Detection deliberately ignores `ytdlp_enabled`, so Settings can show what is installed.
pub(crate) struct ToolSetup {
    pub releases: Releases,
    /// `<app data>/tools/yt-dlp`.
    pub managed: PathBuf,
    pub ytdlp_path: Option<PathBuf>,
    pub ffmpeg_path: Option<PathBuf>,
}

pub(crate) struct Report {
    pub job: Job,
    pub found: Found,
    /// The latest release tag, when a check ran and succeeded.
    pub latest: Option<String>,
    pub error: Option<String>,
}

pub(crate) struct Found {
    pub ytdlp: Option<YtDlp>,
    pub deno: Option<String>,
    pub ffmpeg: Option<PathBuf>,
}

/// Runs `job`, then detects the tools again, so the report always carries the current state.
pub(crate) async fn run(setup: Arc<ToolSetup>, job: Job) -> Report {
    let mut error = None;
    if job == Job::Install
        && let Err(message) = install(&setup).await
    {
        error = Some(message);
    }
    let found = detect(&setup).await;
    let mut latest = None;
    if matches!(job, Job::Check { .. }) && found.ytdlp.is_some() {
        match setup.releases.latest_tag().await {
            Ok(tag) => latest = Some(tag),
            Err(failure) => error = Some(failure.to_string()),
        }
    }
    Report {
        job,
        found,
        latest,
        error,
    }
}

impl ToolStatus {
    /// The status after `report`; `update` is the previously known newer release.
    pub(crate) fn from_report(report: &Report, setup: &ToolSetup, update: Option<String>) -> Self {
        let version = report
            .found
            .ytdlp
            .as_ref()
            .map(|ytdlp| ytdlp.version().to_owned());
        let shown_error = match report.job {
            Job::Check { requested } => requested,
            Job::Install => true,
            Job::Detect => false,
        };
        Self {
            ytdlp_managed: report
                .found
                .ytdlp
                .as_ref()
                .is_some_and(|ytdlp| ytdlp.program() == setup.managed),
            // A fresh check replaces the known release; an install may have made it current.
            ytdlp_update: report
                .latest
                .clone()
                .or(update)
                .filter(|latest| version.as_deref().is_some_and(|v| is_newer(latest, v))),
            ytdlp: version,
            deno: report.found.deno.clone(),
            ffmpeg: report.found.ffmpeg.clone(),
            busy: false,
            error: report.error.clone().filter(|_| shown_error),
        }
    }
}

/// Once a day (Q4), and only with the backend on. A clock set back by a day also counts as due.
pub(crate) fn release_check_due(settings: &Settings, now: u64) -> bool {
    settings.ytdlp_enabled
        && settings
            .ytdlp_release_checked
            .is_none_or(|checked| now.abs_diff(checked) >= DAY_SECS)
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

async fn detect(setup: &ToolSetup) -> Found {
    // Short: the start-up hold waits for this detection, and deno is only shown in Settings.
    let deno = tokio::time::timeout(DENO_TIMEOUT, rd_ytdlp::deno_version());
    let (ytdlp, deno) = tokio::join!(
        YtDlp::discover(setup.ytdlp_path.as_deref(), &setup.managed),
        deno
    );
    Found {
        ytdlp: ytdlp.ok(),
        deno: deno.ok().flatten(),
        ffmpeg: rd_media::Ffmpeg::locate(setup.ffmpeg_path.as_deref())
            .ok()
            .map(|ffmpeg| ffmpeg.program().to_path_buf()),
    }
}

/// The managed copy (or none yet) is downloaded again from the latest release; any other install
/// updates itself with `yt-dlp -U`.
async fn install(setup: &ToolSetup) -> Result<(), String> {
    match YtDlp::discover(setup.ytdlp_path.as_deref(), &setup.managed).await {
        Ok(found) if found.program() != setup.managed => {
            found.update().await.map_err(|error| error.to_string())?;
        }
        // A configured path always wins, so a managed copy would never be used.
        Err(_) if setup.ytdlp_path.is_some() => {
            return Err(
                "the configured yt-dlp path does not work; clear it to use the managed copy".into(),
            );
        }
        _ => {
            let releases = &setup.releases;
            let tag = releases.latest_tag().await;
            let tag = tag.map_err(|error| error.to_string())?;
            let installed = releases.install(&tag, &setup.managed).await;
            installed.map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_check_runs_once_a_day_with_the_backend_on() {
        let now = 1_800_000_000;
        let checked = |at: Option<u64>, enabled: bool| Settings {
            ytdlp_release_checked: at,
            ytdlp_enabled: enabled,
            ..Settings::default()
        };

        assert!(release_check_due(&checked(None, true), now));
        assert!(!release_check_due(
            &checked(Some(now - DAY_SECS + 60), true),
            now
        ));
        assert!(release_check_due(&checked(Some(now - DAY_SECS), true), now));
        assert!(release_check_due(&checked(Some(now + DAY_SECS), true), now));
        assert!(!release_check_due(&checked(None, false), now));
    }
}
