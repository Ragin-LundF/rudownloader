use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::account::Account;

/// User settings (R28). Missing fields fall back to their defaults, so older files keep loading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub download_folder: PathBuf,
    pub max_parallel_downloads: u32,
    pub max_downloads_per_host: u32,
    pub chunks_per_download: u32,
    pub speed_limit_enabled: bool,
    pub speed_limit_bytes_per_sec: u64,
    pub clipboard_monitoring: bool,
    pub click_n_load: bool,
    pub ffmpeg_path: Option<PathBuf>,
    pub ytdlp_enabled: bool,
    pub ytdlp_path: Option<PathBuf>,
    /// When the latest yt-dlp release was last looked up (Unix seconds); the check runs once a day (Q4).
    pub ytdlp_release_checked: Option<u64>,
    pub preferred_video_quality: VideoQuality,
    /// `None` = system language.
    pub subtitle_language: Option<String>,
    pub language: Language,
    pub theme: Theme,
    pub file_exists: FileExistsPolicy,
    pub extract_to_subfolder: bool,
    pub delete_archives_after_extract: bool,
    pub finished_cleanup: FinishedCleanup,
    /// Site logins in the user's order (04 R1); no secrets.
    pub accounts: Vec<Account>,
    /// Plugin settings by section and plugin id, e.g. `[extractor.magentamusik]`; unknown sections are kept.
    #[serde(flatten)]
    pub plugins: BTreeMap<String, toml::Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_folder: std::env::home_dir().unwrap_or_default().join("Downloads"),
            max_parallel_downloads: 3,
            max_downloads_per_host: 2,
            chunks_per_download: 4,
            speed_limit_enabled: false,
            speed_limit_bytes_per_sec: 1024 * 1024,
            clipboard_monitoring: false,
            click_n_load: true,
            ffmpeg_path: None,
            ytdlp_enabled: true,
            ytdlp_path: None,
            ytdlp_release_checked: None,
            preferred_video_quality: VideoQuality::Highest,
            subtitle_language: None,
            language: Language::En,
            theme: Theme::System,
            file_exists: FileExistsPolicy::Rename,
            extract_to_subfolder: true,
            delete_archives_after_extract: true,
            finished_cleanup: FinishedCleanup::Never,
            accounts: Vec::new(),
            plugins: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VideoQuality {
    Highest,
    #[serde(rename = "2160p")]
    P2160,
    #[serde(rename = "1440p")]
    P1440,
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "720p")]
    P720,
    AudioOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    En,
    De,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Light,
    Dark,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileExistsPolicy {
    Ask,
    Rename,
    Overwrite,
    Skip,
}

/// When finished downloads leave the Downloads list on their own; their files always stay on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FinishedCleanup {
    Never,
    /// Once every link is finished and the package's post-processing (extraction) is done.
    WhenPackageFinished,
    /// When the app starts, before the lists show.
    AtStart,
}
