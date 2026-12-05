use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::{DownloadState, Transfer};

/// Runs one `Transfer` of its protocol. Pausing drops the future; `ctx.state` holds what to resume from.
#[async_trait]
pub trait Downloader: Send + Sync {
    /// Key matching [`Transfer::protocol`].
    fn protocol(&self) -> &'static str;
    async fn download(
        &self,
        transfer: &Transfer,
        ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError>;

    /// Deletes the work data of a removed download: the part file and this downloader's own side
    /// files. Best effort, called on a blocking thread; missing files are fine.
    fn cleanup(&self, part_path: &Path) {
        let _ = std::fs::remove_file(part_path);
    }
}

/// How a download ended; `path` is the final file, which may differ from the planned name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    Completed {
        path: PathBuf,
    },
    /// The file already existed and the file-exists policy says skip.
    Skipped {
        path: PathBuf,
    },
}

pub struct DownloadCtx {
    pub headers: Vec<(String, String)>,
    pub part_path: PathBuf,
    /// Resume data, shared with the engine, which snapshots it for the periodic flush while the
    /// download runs. The downloader updates it only after the matching data is written to the part
    /// file (page cache), so the stored state never claims bytes the part file lacks.
    pub state: Arc<Mutex<Option<DownloadState>>>,
    /// Bytes written so far; read by the engine to aggregate progress.
    pub downloaded: Arc<AtomicU64>,
    /// The size the link check found; a download that turns out another size fails with
    /// [`DownloadError::SizeChanged`] instead of finishing as another file.
    pub expected_size: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("unsupported protocol: {0}")]
    Unsupported(String),
    #[error("network error: {0}")]
    Network(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("downloader panicked")]
    Panicked,
    #[error("DRM-protected ({scheme}), not supported")]
    Drm { scheme: String },
    /// A stream the downloader cannot handle: broken or live playlist, unknown encryption.
    #[error("unsupported stream: {0}")]
    Stream(String),
    #[error(
        "ffmpeg not found: install it with `brew install ffmpeg` (Terminal) or set its path in Settings"
    )]
    FfmpegMissing,
    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),
    #[error("size changed (expected {expected} bytes, got {got})")]
    SizeChanged { expected: u64, got: u64 },
    /// A restricted item ([`crate::MediaItem::restricted`]) tried to reach this machine or the local
    /// network, or has no guarded downloader (SSRF guard, Q-313). Same text as the extractor's
    /// `LocalAddress`, so the user is offered "Allow anyway".
    #[error("blocked: local address")]
    LocalAddress,
}

#[derive(Default, Clone)]
pub struct DownloaderRegistry {
    by_protocol: HashMap<&'static str, Arc<dyn Downloader>>,
    guarded: HashMap<&'static str, Arc<dyn Downloader>>,
}

impl DownloaderRegistry {
    pub fn register(&mut self, downloader: Arc<dyn Downloader>) {
        self.by_protocol.insert(downloader.protocol(), downloader);
    }

    /// The downloader for restricted items ([`crate::MediaItem::restricted`]) of its protocol.
    pub fn register_guarded(&mut self, downloader: Arc<dyn Downloader>) {
        self.guarded.insert(downloader.protocol(), downloader);
    }

    /// The guarded downloader of `protocol`. Fails closed: a protocol without one is refused as
    /// [`DownloadError::LocalAddress`], so the user decides with "Allow anyway".
    pub fn get_guarded(&self, protocol: &str) -> Result<Arc<dyn Downloader>, DownloadError> {
        self.guarded
            .get(protocol)
            .cloned()
            .ok_or(DownloadError::LocalAddress)
    }

    pub fn get(&self, protocol: &str) -> Result<Arc<dyn Downloader>, DownloadError> {
        self.by_protocol
            .get(protocol)
            .cloned()
            .ok_or_else(|| DownloadError::Unsupported(protocol.to_owned()))
    }
}
