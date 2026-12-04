use std::collections::HashMap;
use std::path::PathBuf;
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
    /// download runs. The downloader updates it only after the matching data is flushed to disk,
    /// so the stored state never claims bytes the part file lacks.
    pub state: Arc<Mutex<Option<DownloadState>>>,
    /// Bytes written so far; read by the engine to aggregate progress.
    pub downloaded: Arc<AtomicU64>,
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("unsupported protocol: {0}")]
    Unsupported(String),
    #[error("network error: {0}")]
    Network(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Default)]
pub struct DownloaderRegistry {
    by_protocol: HashMap<&'static str, Arc<dyn Downloader>>,
}

impl DownloaderRegistry {
    pub fn register(&mut self, downloader: Arc<dyn Downloader>) {
        self.by_protocol.insert(downloader.protocol(), downloader);
    }

    pub fn get(&self, protocol: &str) -> Result<Arc<dyn Downloader>, DownloadError> {
        self.by_protocol
            .get(protocol)
            .cloned()
            .ok_or_else(|| DownloadError::Unsupported(protocol.to_owned()))
    }
}
