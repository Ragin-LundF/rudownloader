use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use rd_cnl::CnlServer;
use rd_core::{DownloadState, Link, LinkId, LinkStatus, PackageId, PackageList, Settings, Variant};
use url::Url;

use super::ToolStatus;
use super::actor::{Actor, Live, lock};

/// Everything the UI renders, published about 4 times per second while something changes.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub packages: Vec<PackageView>,
    /// Added URLs still being resolved.
    pub resolving: Vec<Url>,
    /// All downloads together, bytes per second.
    pub speed: u64,
    /// Where the Click'n'Load server listens; `None` when it is off or failed.
    pub cnl_addr: Option<SocketAddr>,
    pub tools: ToolStatus,
    /// The settings in use (the last ones saved).
    pub settings: Arc<Settings>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PackageView {
    pub id: PackageId,
    pub name: String,
    pub folder: PathBuf,
    pub list: PackageList,
    /// The package's post-processing ran (succeeded or failed); false while pending or running.
    pub post_processed: bool,
    pub links: Vec<LinkView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LinkView {
    pub id: LinkId,
    pub url: Url,
    pub title: String,
    pub file_name: String,
    /// Add links page only (empty in Downloads, where the choice is made): best first.
    pub variants: Vec<Variant>,
    pub selected: usize,
    pub status: LinkStatus,
    pub downloaded: u64,
    pub total: Option<u64>,
    /// Bytes per second.
    pub speed: u64,
    pub final_path: Option<PathBuf>,
    /// False for links that failed while being checked: Start ignores them, only remove and re-add helps.
    pub startable: bool,
}

/// Updates the download speeds and builds a snapshot when anything changed or bytes are moving;
/// `None` when idle, so an idle UI gets no new frame.
pub(super) fn snapshot_if_changed(actor: &mut Actor) -> Option<Snapshot> {
    let now = Instant::now();
    let seconds = now.duration_since(actor.last_progress).as_secs_f64();
    actor.last_progress = now;
    let mut moving = false;
    for live in actor.live.values_mut() {
        let bytes = live.downloaded.load(Ordering::Relaxed);
        let delta = bytes.saturating_sub(live.last_bytes);
        live.last_bytes = bytes;
        // shortcut: speed over one 250 ms tick, unsmoothed; average it if the display jumps too much.
        live.speed = if seconds > 0.0 {
            (delta as f64 / seconds) as u64
        } else {
            0
        };
        moving |= delta > 0;
    }
    // One more snapshot after the bytes stop, so the speeds drop to 0.
    let publish = actor.changed || moving || actor.moving;
    actor.moving = moving;
    if !publish {
        return None;
    }
    actor.changed = false;
    Some(Snapshot {
        packages: actor
            .packages
            .iter()
            .map(|package| PackageView {
                id: package.id,
                name: package.name.clone(),
                folder: package.folder.clone(),
                list: package.list,
                post_processed: actor.post_processing_done.contains(&package.id),
                links: package
                    .links
                    .iter()
                    .map(|link| {
                        let pending = package.list == PackageList::AddLinks;
                        link_view(link, actor.live.get(&link.id), pending)
                    })
                    .collect(),
            })
            .collect(),
        resolving: actor.resolving.clone(),
        speed: actor.live.values().map(|live| live.speed).sum(),
        cnl_addr: actor.cnl.as_ref().map(CnlServer::local_addr),
        tools: actor.tools.clone(),
        settings: Arc::new(actor.settings.clone()),
    })
}

/// `pending`: on the Add links page, so the variants are copied for the choice.
fn link_view(link: &Link, live: Option<&Live>, pending: bool) -> LinkView {
    let (done, size) = match live {
        Some(live) => http_progress(lock(&live.state).as_ref()),
        None => http_progress(link.state.as_ref()),
    };
    let total = size.or(link.item.size);
    let downloaded = match live {
        Some(live) => live.downloaded.load(Ordering::Relaxed),
        None if link.status == LinkStatus::Finished => total.unwrap_or(0),
        None => done,
    };
    LinkView {
        id: link.id,
        url: link.item.source_url.clone(),
        title: link.item.title.clone(),
        file_name: link.item.file_name.clone(),
        variants: if pending {
            link.item.variants.clone()
        } else {
            Vec::new()
        },
        selected: link.item.selected,
        status: link.status.clone(),
        downloaded,
        total,
        speed: live.map_or(0, |live| live.speed),
        final_path: link.final_path.clone(),
        startable: super::resolved::is_startable(link),
    }
}

/// Bytes done and file size from HTTP resume data; segment downloads count segments, not bytes.
pub(super) fn http_progress(state: Option<&DownloadState>) -> (u64, Option<u64>) {
    match state {
        Some(DownloadState::Http(state)) => (
            state.chunks.iter().map(|chunk| chunk.done).sum(),
            state.size,
        ),
        _ => (0, None),
    }
}
