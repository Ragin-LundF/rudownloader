use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use rd_cnl::CnlServer;
use rd_core::{
    Account, AccountId, AccountSource, DownloadState, Link, LinkId, LinkStatus, PackageId,
    PackageList, Settings, Transfer, Variant,
};
use rd_ytdlp::{CookieProblem, uses_keychain};
use url::Url;

use super::ToolStatus;
use super::actor::{Actor, Live, lock};
use crate::accounts::AccountState;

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
    /// Site accounts in the user's order (04 R13).
    pub accounts: Vec<AccountView>,
}

impl Snapshot {
    /// For the Accounts badge.
    pub fn bad_accounts(&self) -> usize {
        self.accounts.iter().filter(|view| view.is_bad()).count()
    }
}

/// One account row. Never holds cookies or the path of a cookie file: the source names the browser
/// and profile, or the picked file's name only.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountView {
    pub account: Account,
    /// The last check or use; `None` = unchecked (every account after a start, until checked).
    pub state: Option<AccountState>,
    pub checking: bool,
    /// Chrome family: macOS asks for the keychain password; explain "Always Allow" (R9).
    pub keychain_prompt: bool,
}

impl AccountView {
    /// `bad` and enabled: a disabled account is never used, so its problem needs no attention.
    pub fn is_bad(&self) -> bool {
        self.account.enabled && self.state.is_some_and(|state| state.is_bad())
    }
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
    /// The site account the link's yt-dlp download uses (R15: "via account" while it runs).
    pub via_account: Option<AccountId>,
    /// The account's cookies did not work for this link: the run went on without them (R8).
    pub login_failed: Option<CookieProblem>,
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
    let usable: HashSet<AccountId> = actor
        .settings
        .accounts
        .iter()
        .filter(|account| account.enabled)
        .filter(|account| {
            !actor
                .accounts
                .get(&account.id)
                .is_some_and(AccountState::is_bad)
        })
        .map(|account| account.id)
        .collect();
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
                        let failures = &actor.login_failures;
                        let live = actor.live.get(&link.id);
                        link_view(link, live, pending, failures, &usable)
                    })
                    .collect(),
            })
            .collect(),
        resolving: actor.resolving.clone(),
        speed: actor.live.values().map(|live| live.speed).sum(),
        cnl_addr: actor.cnl.as_ref().map(CnlServer::local_addr),
        tools: actor.tools.clone(),
        settings: Arc::new(actor.settings.clone()),
        accounts: actor
            .settings
            .accounts
            .iter()
            .map(|account| AccountView {
                account: account.clone(),
                state: actor.accounts.get(&account.id).copied(),
                checking: actor.checking.contains_key(&account.id),
                keychain_prompt: matches!(
                    &account.source,
                    AccountSource::Browser { browser, .. } if uses_keychain(browser)
                ),
            })
            .collect(),
    })
}

/// The selected variant's yt-dlp transfer: the URL yt-dlp runs on and the remembered account.
pub(super) fn ytdlp_transfer(link: &Link) -> Option<(&Url, Option<AccountId>)> {
    match &link.item.variants.get(link.item.selected)?.transfer {
        Transfer::YtDlp { url, account, .. } => Some((url, *account)),
        _ => None,
    }
}

/// A failed resolve has no variants yet, so its source URL counts too.
fn login_failed(link: &Link, failures: &HashMap<Url, CookieProblem>) -> Option<CookieProblem> {
    let transfer_url = ytdlp_transfer(link).map(|(url, _)| url);
    std::iter::once(&link.item.source_url)
        .chain(transfer_url)
        .find_map(|url| failures.get(url).copied())
}

/// `pending`: on the Add links page, so the variants are copied for the choice. `usable`: the
/// accounts yt-dlp may use (enabled, not `bad`).
fn link_view(
    link: &Link,
    live: Option<&Live>,
    pending: bool,
    failures: &HashMap<Url, CookieProblem>,
    usable: &HashSet<AccountId>,
) -> LinkView {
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
        via_account: ytdlp_transfer(link)
            .and_then(|(_, account)| account)
            .filter(|account| usable.contains(account)),
        login_failed: login_failed(link, failures),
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
