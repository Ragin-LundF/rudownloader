//! The core's single task: owns the lists, turns commands and download events into changes, and
//! publishes snapshots and batched database writes.

mod accounts;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use rd_cnl::{CnlLinks, CnlServer};
use rd_core::file_name::sanitize;
use rd_core::plugin::{
    DownloadCtx, DownloadError, DownloadOutcome, DownloaderRegistry, Finished, PostProcessorChain,
};
use rd_core::{
    AccountId, DownloadState, FinishedCleanup, Link, LinkId, LinkStatus, MediaItem, Package,
    PackageId, PackageList, Settings,
};
use rd_engine::{DownloadStatus, Limits, QueuedDownload, Scheduler, SchedulerEvent};
use rd_extract::{Pipeline, Resolution, extract_urls, normalized, split_duplicates};
use rd_net::RateLimiter;
use rd_store::Store;
use rd_ytdlp::{AccountUse, CookieProblem, YtDlp};
use tokio::sync::{broadcast, mpsc, watch};
use url::Url;

use super::command::{EVENT_BUFFER, Outlet};
use super::compose::{self, Assembled, Components};
use super::files::{free_part_path, package_folder, remove_link_files, subfolder_inside};
use super::persist::Flushed;
use super::resolved::is_startable;
use super::{Command, Core, Event, Snapshot, persist, resolved, snapshot};
use crate::accounts::AccountStates;
use crate::tools::{self, Job, Report, ToolSetup, ToolStatus};

const PROGRESS_EVERY: Duration = Duration::from_millis(250);
const FLUSH_EVERY: Duration = Duration::from_secs(2);
/// How often the daily yt-dlp release check looks whether it is due.
const TOOL_CHECK_EVERY: Duration = Duration::from_secs(60 * 60);

pub(super) struct Parts {
    pub settings: Settings,
    pub settings_file: PathBuf,
    pub store: Store,
    pub packages: Vec<Package>,
    pub post_processed: HashSet<PackageId>,
    pub pipeline: Pipeline,
    pub registry: DownloaderRegistry,
    pub chain: PostProcessorChain,
    pub limiter: Arc<RateLimiter>,
    pub cnl_port: u16,
    pub tools: ToolSetup,
    pub components: Components,
    pub account_uses: mpsc::UnboundedReceiver<(Url, AccountUse)>,
    pub home: Option<PathBuf>,
}

/// A queued or running download: the engine's shared progress and resume data.
pub(super) struct Live {
    pub state: Arc<Mutex<Option<DownloadState>>>,
    pub downloaded: Arc<AtomicU64>,
    pub last_bytes: u64,
    pub speed: u64,
}

/// One input URL resolved; `package` overrides the grouping (Click'n'Load package name), `replaces`
/// is the Add links entry a recheck replaces.
pub(super) struct Added {
    pub resolution: Resolution,
    pub package: Option<String>,
    pub deep_analyse: bool,
    pub replaces: Option<LinkId>,
}

pub(super) struct Actor {
    pub settings: Settings,
    pub settings_file: PathBuf,
    pub store: Arc<Mutex<Store>>,
    pub packages: Vec<Package>,
    pub live: HashMap<LinkId, Live>,
    pub resolving: Vec<Url>,
    /// Add links entries found with "deep analyse", so a recheck uses it again.
    /// shortcut: kept in memory only; after a restart a recheck is a plain one. Store it if that matters.
    deep_analysed: HashSet<LinkId>,
    /// Packages to rewrite as a whole (links added, removed or moved).
    pub dirty: HashSet<PackageId>,
    /// Links whose status, paths or state changed; written one by one.
    pub dirty_links: HashSet<LinkId>,
    pub deleted: Vec<PackageId>,
    /// Packages whose post-processing ran or is running; reruns only after a restart interrupted it.
    post_processed: HashSet<PackageId>,
    /// Packages whose post-processing ended (succeeded or failed); `post_processed` minus running ones.
    pub post_processing_done: HashSet<PackageId>,
    pub post_processed_unsaved: Vec<PackageId>,
    /// Removed with "delete files" while running: a completion that was already on its way is deleted.
    pending_delete: HashSet<LinkId>,
    flushing: bool,
    flush_again: bool,
    /// Something changed since the last published snapshot.
    pub changed: bool,
    pub moving: bool,
    pub last_progress: Instant,
    pub cnl: Option<CnlServer>,
    pipeline: Arc<Pipeline>,
    scheduler: Scheduler,
    registry: DownloaderRegistry,
    chain: Arc<PostProcessorChain>,
    limiter: Arc<RateLimiter>,
    next_id: i64,
    outlet: Outlet,
    snapshot: watch::Sender<Arc<Snapshot>>,
    added: mpsc::UnboundedSender<Added>,
    flushed: mpsc::UnboundedSender<Flushed>,
    /// A package's post-processing ran, and whether it succeeded.
    processed: mpsc::UnboundedSender<(PackageId, bool)>,
    cnl_links: mpsc::Sender<CnlLinks>,
    cnl_port: u16,
    pub tools: ToolStatus,
    tool_setup: Arc<ToolSetup>,
    components: Components,
    ytdlp: Option<YtDlp>,
    tool_reports: mpsc::UnboundedSender<Report>,
    /// In memory only (04 R1): every account starts unchecked.
    pub(super) accounts: AccountStates,
    /// Accounts with a check running and when it started; at most one check per account.
    pub(super) checking: HashMap<AccountId, SystemTime>,
    /// Why the account did not work for the URL yt-dlp ran on (R8), shown on its links.
    /// shortcut: in memory only, so the note is gone after a restart; store it if users miss it.
    pub(super) login_failures: HashMap<Url, CookieProblem>,
    /// `None`: the home folder is unknown, so browser cookies cannot be found.
    home: Option<PathBuf>,
    checked: mpsc::UnboundedSender<accounts::Checked>,
}

/// 0 = unlimited.
pub(super) fn speed_limit(settings: &Settings) -> u64 {
    if settings.speed_limit_enabled {
        settings.speed_limit_bytes_per_sec
    } else {
        0
    }
}

fn limits(settings: &Settings) -> Limits {
    Limits {
        max_parallel: settings.max_parallel_downloads.max(1) as usize,
        max_per_host: settings.max_downloads_per_host.max(1) as usize,
    }
}

/// Whether the settings the downloaders, extractors and post-processing are built with changed.
fn builds_differ(old: &Settings, new: &Settings) -> bool {
    let built_with = |s: &Settings| {
        (
            s.chunks_per_download,
            s.file_exists,
            s.ffmpeg_path.clone(),
            s.ytdlp_enabled,
            s.ytdlp_path.clone(),
            s.preferred_video_quality,
            s.subtitle_language.clone(),
            s.extract_to_subfolder,
            s.delete_archives_after_extract,
            s.plugins.clone(),
        )
    };
    built_with(old) != built_with(new)
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) async fn spawn(parts: Parts) -> Core {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (events, event_rx) = broadcast::channel(EVENT_BUFFER);
    let outlet = Outlet {
        events,
        repaint: Arc::default(),
    };
    let first = Snapshot {
        settings: Arc::new(parts.settings.clone()),
        ..Snapshot::default()
    };
    let (snapshot, snapshot_rx) = watch::channel(Arc::new(first));
    let (added, added_rx) = mpsc::unbounded_channel();
    let (flushed, flushed_rx) = mpsc::unbounded_channel();
    let (processed, processed_rx) = mpsc::unbounded_channel();
    // Small: Click'n'Load answers 503 when the core falls behind.
    let (cnl_links, cnl_rx) = mpsc::channel(16);
    let (tool_reports, tool_rx) = mpsc::unbounded_channel();
    let (checked, checked_rx) = mpsc::unbounded_channel();
    let (scheduler, download_rx) = Scheduler::new(
        parts.registry.clone(),
        limits(&parts.settings),
        tokio::runtime::Handle::current(),
    );
    let next_id = parts
        .packages
        .iter()
        .flat_map(|package| {
            std::iter::once(package.id.0).chain(package.links.iter().map(|link| link.id.0))
        })
        .max()
        .unwrap_or(0)
        + 1;
    let mut actor = Actor {
        settings: parts.settings,
        settings_file: parts.settings_file,
        store: Arc::new(Mutex::new(parts.store)),
        packages: parts.packages,
        live: HashMap::new(),
        resolving: Vec::new(),
        deep_analysed: HashSet::new(),
        dirty: HashSet::new(),
        dirty_links: HashSet::new(),
        deleted: Vec::new(),
        post_processing_done: parts.post_processed.clone(),
        post_processed: parts.post_processed,
        post_processed_unsaved: Vec::new(),
        pending_delete: HashSet::new(),
        flushing: false,
        flush_again: false,
        changed: true,
        moving: false,
        last_progress: Instant::now(),
        cnl: None,
        pipeline: Arc::new(parts.pipeline),
        scheduler,
        registry: parts.registry,
        chain: Arc::new(parts.chain),
        limiter: parts.limiter,
        next_id,
        outlet: outlet.clone(),
        snapshot,
        added,
        flushed,
        processed,
        cnl_links,
        cnl_port: parts.cnl_port,
        tools: ToolStatus::default(),
        tool_setup: Arc::new(parts.tools),
        components: parts.components,
        ytdlp: None,
        tool_reports,
        accounts: AccountStates::new(),
        checking: HashMap::new(),
        login_failures: HashMap::new(),
        home: parts.home,
        checked,
    };
    if actor.settings.click_n_load {
        actor.start_cnl().await;
    }
    actor.run_tools(Job::Detect);
    let receivers = Receivers {
        commands: command_rx,
        downloads: download_rx,
        added: added_rx,
        cnl: cnl_rx,
        flushed: flushed_rx,
        processed: processed_rx,
        tools: tool_rx,
        account_uses: parts.account_uses,
        checked: checked_rx,
    };
    let task = tokio::spawn(actor.run(receivers));
    Core {
        commands,
        events: event_rx,
        repaint: outlet.repaint,
        snapshot: snapshot_rx,
        task,
    }
}

struct Receivers {
    commands: mpsc::UnboundedReceiver<Command>,
    downloads: mpsc::UnboundedReceiver<SchedulerEvent>,
    added: mpsc::UnboundedReceiver<Added>,
    cnl: mpsc::Receiver<CnlLinks>,
    flushed: mpsc::UnboundedReceiver<Flushed>,
    processed: mpsc::UnboundedReceiver<(PackageId, bool)>,
    tools: mpsc::UnboundedReceiver<Report>,
    account_uses: mpsc::UnboundedReceiver<(Url, AccountUse)>,
    checked: mpsc::UnboundedReceiver<accounts::Checked>,
}

impl Actor {
    async fn run(mut self, mut receivers: Receivers) {
        self.start_up(&mut receivers.tools).await;
        let mut progress = tokio::time::interval(PROGRESS_EVERY);
        let mut flush = tokio::time::interval(FLUSH_EVERY);
        let mut tool_check = tokio::time::interval_at(
            tokio::time::Instant::now() + TOOL_CHECK_EVERY,
            TOOL_CHECK_EVERY,
        );
        for timer in [&mut progress, &mut flush, &mut tool_check] {
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        }
        loop {
            // Ticks only while there is something to publish, so an idle core sleeps.
            let publishing = self.changed || self.moving || !self.live.is_empty();
            tokio::select! {
                command = receivers.commands.recv() => match command {
                    Some(command) => self.handle(command).await,
                    // The handle was dropped or shut down.
                    None => break,
                },
                Some(event) = receivers.downloads.recv() => self.on_download_event(event),
                Some(added) = receivers.added.recv() => self.on_resolved(added),
                Some(links) = receivers.cnl.recv() => self.add_cnl_links(links),
                Some(flushed) = receivers.flushed.recv() => self.on_flushed(flushed),
                Some((package, succeeded)) = receivers.processed.recv() => {
                    self.on_post_processed(package, succeeded);
                }
                _ = progress.tick(), if publishing => self.publish(),
                _ = flush.tick() => self.flush(),
                Some(report) = receivers.tools.recv() => self.on_tool_report(report).await,
                Some((url, used)) = receivers.account_uses.recv() => {
                    self.on_account_use(&url, used);
                }
                Some(checked) = receivers.checked.recv() => self.on_checked(checked),
                _ = tool_check.tick() => {
                    if tools::release_check_due(&self.settings, tools::unix_now()) {
                        self.run_tools(Job::Check { requested: false });
                    }
                }
            }
        }
        self.shutdown(receivers).await;
    }

    /// With yt-dlp on, waits for the first tool detection and registers the yt-dlp found. Commands
    /// wait in their channel meanwhile, so links added at start-up are not "unsupported" and stored
    /// yt-dlp downloads don't fail only because yt-dlp was not looked up yet.
    async fn start_up(&mut self, reports: &mut mpsc::UnboundedReceiver<Report>) {
        if self.settings.finished_cleanup == FinishedCleanup::AtStart {
            self.clean_up_at_start();
        }
        if self.settings.ytdlp_enabled {
            // The stored lists show while yt-dlp is looked up.
            self.publish();
            // A hanging yt-dlp must not hold the core; its late report only updates the status.
            let waited = tokio::time::timeout(compose::DISCOVER_TIMEOUT, reports.recv()).await;
            let report = waited.ok().flatten();
            let found = report
                .as_ref()
                .and_then(|report| report.found.ytdlp.clone());
            self.ytdlp = compose::usable_ytdlp(&self.settings, &self.tool_setup.managed, found);
            if let Some(report) = report {
                self.on_tool_report(report).await;
            }
            let settings = self.settings.clone();
            self.reassemble(&settings);
        }
        self.resume_stored();
        if tools::release_check_due(&self.settings, tools::unix_now()) {
            self.run_tools(Job::Check { requested: false });
        }
    }

    async fn handle(&mut self, command: Command) {
        match command {
            Command::AddText { text, deep_analyse } => self.add_text(&text, deep_analyse, None),
            Command::StartPending { packages, paused } => self.start_pending(&packages, paused),
            Command::SelectVariant { link, index } => self.select_variant(link, index),
            Command::Recheck { link, allow_local } => self.recheck(link, allow_local),
            Command::RenamePackage { package, name } => self.rename_package(package, &name),
            Command::SetPackageFolder { package, folder } => {
                self.set_package_folder(package, &folder);
            }
            Command::Start(links) => links.into_iter().for_each(|id| self.start(id)),
            Command::ForceStart(id) => {
                self.start(id);
                self.scheduler.force_start(id);
            }
            Command::Pause(links) => {
                links.into_iter().for_each(|id| self.pause(id));
                self.flush();
            }
            Command::Remove {
                links,
                delete_files,
            } => self.remove(&links, delete_files).await,
            Command::SetSpeedLimit {
                enabled,
                bytes_per_sec,
            } => {
                let mut settings = self.settings.clone();
                settings.speed_limit_enabled = enabled;
                settings.speed_limit_bytes_per_sec = bytes_per_sec;
                self.apply_settings(settings).await;
            }
            Command::SetLimits {
                max_parallel,
                max_per_host,
            } => {
                let mut settings = self.settings.clone();
                settings.max_parallel_downloads = max_parallel;
                settings.max_downloads_per_host = max_per_host;
                self.apply_settings(settings).await;
            }
            Command::SetSettings(settings) => self.apply_settings(*settings).await,
            Command::InstallYtDlp => self.run_tools(Job::Install),
            Command::CheckToolUpdates => self.run_tools(Job::Check { requested: true }),
            Command::AddAccount { id, site, input } => self.add_account(id, &site, input).await,
            Command::RemoveAccount(id) => self.remove_account(id).await,
            Command::MoveAccount { id, up } => self.move_account(id, up).await,
            Command::EnableAccount { id, enabled } => self.enable_account(id, enabled).await,
            Command::CheckAccount(id) => self.check_account(id),
            Command::CheckAllAccounts => self.check_enabled_accounts(),
        }
        self.changed = true;
    }

    /// Downloads that were queued or running when the app stopped go back into the queue (R17).
    fn resume_stored(&mut self) {
        let resume: Vec<LinkId> = self
            .packages
            .iter()
            .filter(|package| package.list == PackageList::Downloads)
            .flat_map(|package| &package.links)
            .filter(|link| matches!(link.status, LinkStatus::Queued | LinkStatus::Running))
            .map(|link| link.id)
            .collect();
        for id in resume {
            self.enqueue(id);
        }
        let packages: Vec<PackageId> = self.packages.iter().map(|package| package.id).collect();
        for id in packages {
            self.check_package(id);
        }
    }

    /// The normalised URLs on both pages and those being resolved (R14).
    fn known_urls(&self) -> HashSet<Url> {
        self.packages
            .iter()
            .flat_map(|package| &package.links)
            .map(|link| &link.item.source_url)
            .chain(&self.resolving)
            .map(normalized)
            .collect()
    }

    fn add_text(&mut self, text: &str, deep_analyse: bool, package: Option<String>) {
        let (new, duplicates) = split_duplicates(extract_urls(text), &self.known_urls());
        if !duplicates.is_empty() {
            self.emit(Event::Duplicates(duplicates));
        }
        for url in new {
            self.resolve(url, deep_analyse, false, package.clone(), None);
        }
    }

    fn resolve(
        &mut self,
        url: Url,
        deep_analyse: bool,
        restricted: bool,
        package: Option<String>,
        replaces: Option<LinkId>,
    ) {
        self.resolving.push(url.clone());
        let scan_depth = if deep_analyse { 2 } else { 1 };
        let (pipeline, added) = (Arc::clone(&self.pipeline), self.added.clone());
        tokio::spawn(async move {
            let resolution = pipeline
                .resolve_with_scan_depth(url, scan_depth, restricted)
                .await;
            // The core stopped: the result is not needed any more.
            let _ = added.send(Added {
                resolution,
                package,
                deep_analyse,
                replaces,
            });
        });
    }

    /// The entry stays until the new result replaces it, so its package (name, folder) is kept.
    /// Only `allow_local` ("Allow anyway") lifts the restriction of a found link.
    fn recheck(&mut self, id: LinkId, allow_local: bool) {
        let Some((package, link)) = self.position(id) else {
            return;
        };
        let item = &self.packages[package].links[link].item;
        let (url, restricted) = (item.source_url.clone(), item.restricted && !allow_local);
        // A second click while the first check runs.
        if self.packages[package].list != PackageList::AddLinks || self.resolving.contains(&url) {
            return;
        }
        let deep_analyse = self.deep_analysed.contains(&id);
        self.resolve(url, deep_analyse, restricted, None, Some(id));
    }

    /// Click'n'Load input is untrusted: the package name is sanitised, links only land on Add links.
    fn add_cnl_links(&mut self, links: CnlLinks) {
        let package = links
            .package
            .filter(|name| !name.trim().is_empty())
            .map(|name| sanitize(&name));
        self.add_text(&links.urls.join("\n"), false, package);
    }

    fn on_resolved(&mut self, added: Added) {
        let Added {
            resolution,
            package,
            deep_analyse,
            replaces,
        } = added;
        self.resolving.retain(|url| *url != resolution.input);
        // Removed first, so its own URL is no duplicate. `None` when the user removed it meanwhile.
        let target = replaces.and_then(|id| self.take_pending_link(id));
        // Two pages can lead to the same file, and a page added again resolves again.
        let mut known = self.known_urls();
        let mut duplicates = Vec::new();
        for (name, item, status) in resolved::links(resolution, package) {
            if status == LinkStatus::Online && !known.insert(normalized(&item.source_url)) {
                duplicates.push(item.source_url);
                continue;
            }
            let id = self.add_pending(name, item, status, target);
            if deep_analyse {
                self.deep_analysed.insert(id);
            }
        }
        if let Some(target) = target {
            self.drop_if_empty(target);
        }
        if !duplicates.is_empty() {
            self.emit(Event::Duplicates(duplicates));
        }
        self.changed = true;
    }

    /// Joins package `into`, else the Add links package of that name, else opens a new one.
    fn add_pending(
        &mut self,
        name: String,
        item: MediaItem,
        status: LinkStatus,
        into: Option<PackageId>,
    ) -> LinkId {
        let link = Link {
            id: LinkId(self.take_id()),
            item,
            status,
            part_path: None,
            final_path: None,
            state: None,
        };
        let id = link.id;
        let existing = match into {
            Some(into) => self.pending_package(into),
            None => self
                .packages
                .iter()
                .position(|package| package.list == PackageList::AddLinks && package.name == name),
        };
        let index = match existing {
            Some(index) => {
                self.packages[index].links.push(link);
                index
            }
            None => {
                let id = PackageId(self.take_id());
                self.packages.push(Package {
                    id,
                    folder: PathBuf::new(),
                    name,
                    list: PackageList::AddLinks,
                    subfolder: None,
                    links: vec![link],
                });
                self.packages.len() - 1
            }
        };
        self.refresh_folder(index);
        self.dirty.insert(self.packages[index].id);
        id
    }

    /// Takes an entry off the Add links page and returns its package, which may be left empty.
    fn take_pending_link(&mut self, id: LinkId) -> Option<PackageId> {
        let (package, link) = self.position(id)?;
        let package = &mut self.packages[package];
        if package.list != PackageList::AddLinks {
            return None;
        }
        package.links.remove(link);
        self.deep_analysed.remove(&id);
        self.dirty.insert(package.id);
        Some(package.id)
    }

    fn drop_if_empty(&mut self, id: PackageId) {
        let Some(index) = self.pending_package(id) else {
            return;
        };
        if self.packages[index].links.is_empty() {
            self.packages.remove(index);
            self.dirty.remove(&id);
            self.deleted.push(id);
        } else {
            self.refresh_folder(index);
        }
    }

    fn pending_package(&self, id: PackageId) -> Option<usize> {
        self.packages
            .iter()
            .position(|package| package.id == id && package.list == PackageList::AddLinks)
    }

    /// The folder the user chose, else it follows the number of downloadable links (UI-Q6) until the
    /// package is started.
    fn refresh_folder(&mut self, index: usize) {
        let package = &mut self.packages[index];
        let download_folder = &self.settings.download_folder;
        package.folder = match &package.subfolder {
            Some(subfolder) => download_folder.join(subfolder),
            None => {
                let files = package
                    .links
                    .iter()
                    .filter(|link| is_startable(link))
                    .count();
                package_folder(download_folder, &package.name, files)
            }
        };
    }

    fn rename_package(&mut self, id: PackageId, name: &str) {
        let Some(index) = self.pending_package(id) else {
            return;
        };
        if name.trim().is_empty() {
            return;
        }
        self.packages[index].name = sanitize(name);
        self.refresh_folder(index);
        self.dirty.insert(id);
    }

    fn set_package_folder(&mut self, id: PackageId, folder: &str) {
        let Some(index) = self.pending_package(id) else {
            return;
        };
        let subfolder = if folder.trim().is_empty() {
            None
        } else {
            match subfolder_inside(&self.settings.download_folder, folder.trim()) {
                Some(subfolder) => Some(subfolder),
                None => return,
            }
        };
        self.packages[index].subfolder = subfolder;
        self.refresh_folder(index);
        self.dirty.insert(id);
    }

    /// Links that failed while being checked stay on Add links in a package of their own.
    fn start_pending(&mut self, ids: &[PackageId], paused: bool) {
        let mut queued = Vec::new();
        // New packages pushed below are not visited: the range is fixed here.
        for index in 0..self.packages.len() {
            let package = &mut self.packages[index];
            if package.list != PackageList::AddLinks || !ids.contains(&package.id) {
                continue;
            }
            let (startable, failed): (Vec<Link>, Vec<Link>) = std::mem::take(&mut package.links)
                .into_iter()
                .partition(is_startable);
            if startable.is_empty() {
                package.links = failed;
                continue;
            }
            package.links = startable;
            if !failed.is_empty() {
                let rest = Package {
                    id: PackageId(self.take_id()),
                    name: self.packages[index].name.clone(),
                    folder: PathBuf::new(),
                    list: PackageList::AddLinks,
                    subfolder: self.packages[index].subfolder.clone(),
                    links: failed,
                };
                self.dirty.insert(rest.id);
                self.packages.push(rest);
                self.refresh_folder(self.packages.len() - 1);
            }
            // The download folder may have changed since the links were added.
            self.refresh_folder(index);
            let package = &mut self.packages[index];
            package.list = PackageList::Downloads;
            for link in &mut package.links {
                if link.status == LinkStatus::Online {
                    link.status = if paused {
                        LinkStatus::Paused
                    } else {
                        LinkStatus::Queued
                    };
                    queued.push(link.id);
                }
            }
            self.dirty.insert(package.id);
        }
        if !paused {
            queued.into_iter().for_each(|id| self.enqueue(id));
        }
    }

    fn select_variant(&mut self, id: LinkId, index: usize) {
        let Some((package, link)) = self.position(id) else {
            return;
        };
        let package = &mut self.packages[package];
        let item = &mut package.links[link].item;
        let unchanged = index == item.selected || index >= item.variants.len();
        if package.list != PackageList::AddLinks || unchanged {
            return;
        }
        let (old, new) = (
            &item.variants[item.selected].container,
            &item.variants[index].container,
        );
        if let Some(stem) = item.file_name.strip_suffix(&format!(".{old}")) {
            item.file_name = sanitize(&format!("{stem}.{new}"));
        }
        item.selected = index;
        item.size = item.variants[index].size;
        self.dirty.insert(package.id);
    }

    /// Resumes a paused or failed download (also one paused before a restart).
    fn start(&mut self, id: LinkId) {
        let Some((package, link)) = self.position(id) else {
            return;
        };
        let package = &self.packages[package];
        let link = &package.links[link];
        let startable = is_startable(link)
            && matches!(
                link.status,
                LinkStatus::Paused | LinkStatus::Failed { .. } | LinkStatus::Queued
            );
        if package.list != PackageList::Downloads || !startable {
            return;
        }
        if self.live.contains_key(&id) {
            self.scheduler.start(id);
        } else {
            self.enqueue(id);
        }
    }

    /// Marks the link paused at once, so a flush before the scheduler's event stores it paused.
    fn pause(&mut self, id: LinkId) {
        let Some((package, link)) = self.position(id) else {
            return;
        };
        let link = &mut self.packages[package].links[link];
        if matches!(link.status, LinkStatus::Queued | LinkStatus::Running) {
            link.status = LinkStatus::Paused;
            self.dirty_links.insert(id);
        }
        self.scheduler.pause(id);
    }

    /// Hands the link to the scheduler: picks its part path, creates the folder.
    fn enqueue(&mut self, id: LinkId) {
        let Some((package, link)) = self.position(id) else {
            return;
        };
        match self.prepare(package, link) {
            Ok(download) => {
                self.live.insert(
                    id,
                    Live {
                        state: Arc::clone(&download.ctx.state),
                        downloaded: Arc::clone(&download.ctx.downloaded),
                        // Starts at the bytes already done, so a resume shows no speed spike.
                        last_bytes: download.ctx.downloaded.load(Ordering::Relaxed),
                        speed: 0,
                    },
                );
                self.scheduler.add(download);
            }
            Err(reason) => {
                self.packages[package].links[link].status = LinkStatus::Failed { reason }
            }
        }
        self.dirty_links.insert(id);
    }

    fn prepare(&mut self, package: usize, link: usize) -> Result<QueuedDownload, String> {
        let part_path = match &self.packages[package].links[link].part_path {
            Some(path) => path.clone(),
            None => {
                let folder = &self.packages[package].folder;
                let file_name = &self.packages[package].links[link].item.file_name;
                let path = free_part_path(folder, file_name, |candidate| {
                    self.packages
                        .iter()
                        .flat_map(|package| &package.links)
                        .any(|link| link.part_path.as_deref() == Some(candidate))
                });
                self.packages[package].links[link].part_path = Some(path.clone());
                path
            }
        };
        if let Some(folder) = part_path.parent() {
            std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
        }
        let link = &self.packages[package].links[link];
        let (done, _) = snapshot::http_progress(link.state.as_ref());
        let variant = link
            .item
            .variants
            .get(link.item.selected)
            .ok_or("no downloadable variant")?;
        Ok(QueuedDownload {
            id: link.id,
            host: link
                .item
                .source_url
                .host_str()
                .unwrap_or_default()
                .to_owned(),
            transfer: variant.transfer.clone(),
            ctx: DownloadCtx {
                headers: link.item.headers.clone(),
                part_path,
                state: Arc::new(Mutex::new(link.state.clone())),
                downloaded: Arc::new(AtomicU64::new(done)),
                expected_size: variant.size,
            },
            restricted: link.item.restricted,
        })
    }

    async fn remove(&mut self, ids: &[LinkId], delete_files: bool) {
        let mut removed = Vec::new();
        let mut left = HashSet::new();
        for &id in ids {
            let Some((package, link)) = self.position(id) else {
                continue;
            };
            if self.live.remove(&id).is_some() && delete_files {
                self.pending_delete.insert(id);
            }
            self.scheduler.stop(id);
            self.deep_analysed.remove(&id);
            removed.push(self.packages[package].links.remove(link));
            let package_id = self.packages[package].id;
            if self.packages[package].links.is_empty() {
                self.packages.remove(package);
                self.dirty.remove(&package_id);
                self.deleted.push(package_id);
            } else {
                if self.packages[package].list == PackageList::AddLinks {
                    self.refresh_folder(package);
                }
                self.dirty.insert(package_id);
                left.insert(package_id);
            }
        }
        for link in &removed {
            self.login_failures.remove(&link.item.source_url);
            if let Some((url, _)) = snapshot::ytdlp_transfer(link) {
                self.login_failures.remove(url);
            }
        }
        let registry = self.registry.clone();
        let cleanup = tokio::task::spawn_blocking(move || {
            remove_link_files(&removed, delete_files, &registry);
        });
        // Only fails if the cleanup panicked; the entries are gone either way.
        let _ = cleanup.await;
        // Removing the last unfinished link can complete a package.
        for package in left {
            self.check_package(package);
        }
        self.flush();
    }

    async fn apply_settings(&mut self, mut settings: Settings) {
        // The core's own bookkeeping, not a user choice: the sender's copy may be older.
        settings.ytdlp_release_checked = self.settings.ytdlp_release_checked;
        // Changed only by the account commands, so an older copy cannot undo one.
        settings.accounts = self.settings.accounts.clone();
        if builds_differ(&self.settings, &settings) {
            self.rebuild(&settings).await;
        }
        self.limiter.set_limit(speed_limit(&settings));
        self.scheduler.set_limits(limits(&settings));
        match (settings.click_n_load, self.cnl.is_some()) {
            (true, false) => self.start_cnl().await,
            (false, true) => self.cnl = None,
            _ => {}
        }
        let folder_moved = self.settings.download_folder != settings.download_folder;
        self.settings = settings;
        if folder_moved {
            self.refresh_pending_folders();
        }
        self.save_settings().await;
    }

    /// Unstarted packages follow the download folder; started ones keep where they write.
    fn refresh_pending_folders(&mut self) {
        for index in 0..self.packages.len() {
            if self.packages[index].list == PackageList::AddLinks {
                self.refresh_folder(index);
                self.dirty.insert(self.packages[index].id);
            }
        }
        self.flush();
    }

    /// New downloads, resolves and post-processing use parts built from `settings`; running ones keep
    /// theirs. Changed tool paths are detected again.
    async fn rebuild(&mut self, settings: &Settings) {
        let old = &self.settings;
        let ytdlp_moved =
            old.ytdlp_path != settings.ytdlp_path || old.ytdlp_enabled != settings.ytdlp_enabled;
        let tools_moved = ytdlp_moved || old.ffmpeg_path != settings.ffmpeg_path;
        // shortcut: the Detect job below looks yt-dlp up once more for the status; reusing its report
        // would need the job to always run (it is skipped while another one runs).
        if ytdlp_moved {
            self.ytdlp = compose::discover_ytdlp(settings, &self.tool_setup.managed).await;
        }
        self.reassemble(settings);
        if tools_moved {
            let setup = &self.tool_setup;
            self.tool_setup = Arc::new(ToolSetup {
                releases: setup.releases.clone(),
                managed: setup.managed.clone(),
                ytdlp_path: settings.ytdlp_path.clone(),
                ffmpeg_path: settings.ffmpeg_path.clone(),
            });
            // shortcut: skipped while another tool job runs; "Check now" detects again.
            self.run_tools(Job::Detect);
        }
    }

    fn reassemble(&mut self, settings: &Settings) {
        // Fails only for a broken built-in extractor pattern; the parts in use then stay.
        if let Ok(Assembled {
            pipeline,
            registry,
            chain,
        }) = self
            .components
            .assemble(settings, self.ytdlp.clone(), &self.accounts)
        {
            self.pipeline = Arc::new(pipeline);
            self.scheduler.set_registry(registry.clone());
            self.registry = registry;
            self.chain = Arc::new(chain);
        }
    }

    async fn save_settings(&mut self) {
        if let Err(error) = persist::save_settings(&self.settings_file, &self.settings).await {
            self.emit(Event::StoreFailed(error));
        }
    }

    /// Starts a tool job unless one is running (the UI shows `busy`).
    fn run_tools(&mut self, job: Job) {
        if self.tools.busy {
            return;
        }
        self.tools.busy = true;
        self.tools.error = None;
        self.changed = true;
        let (setup, reports) = (Arc::clone(&self.tool_setup), self.tool_reports.clone());
        tokio::spawn(async move {
            // The core stopped: nothing left to report to.
            let _ = reports.send(tools::run(setup, job).await);
        });
    }

    async fn on_tool_report(&mut self, report: Report) {
        let update = self.tools.ytdlp_update.take();
        self.tools = ToolStatus::from_report(&report, &self.tool_setup, update);
        self.changed = true;
        // Also a detection that came after the start-up hold gave up waiting.
        if report.job == Job::Detect {
            let found = report.found.ytdlp.clone();
            let ytdlp = compose::usable_ytdlp(&self.settings, &self.tool_setup.managed, found);
            if ytdlp != self.ytdlp {
                self.ytdlp = ytdlp;
                let settings = self.settings.clone();
                self.reassemble(&settings);
            }
        }
        if report.latest.is_some() {
            self.settings.ytdlp_release_checked = Some(tools::unix_now());
            self.save_settings().await;
        }
    }

    async fn start_cnl(&mut self) {
        match CnlServer::start(self.cnl_port, self.cnl_links.clone()).await {
            Ok(server) => self.cnl = Some(server),
            Err(error) => self.emit(Event::CnlUnavailable(error.to_string())),
        }
        self.changed = true;
    }

    fn on_download_event(&mut self, event: SchedulerEvent) {
        let Some((package, link)) = self.position(event.id) else {
            self.on_removed_download_event(event);
            return;
        };
        let status = match event.status {
            DownloadStatus::Queued => LinkStatus::Queued,
            DownloadStatus::Running => LinkStatus::Running,
            DownloadStatus::Paused => LinkStatus::Paused,
            DownloadStatus::Failed(error) => {
                if let DownloadError::SizeChanged { got, .. } = *error {
                    self.take_new_size(package, link, got);
                }
                LinkStatus::Failed {
                    reason: error.to_string(),
                }
            }
            DownloadStatus::Completed(outcome) => {
                let entry = &mut self.packages[package].links[link];
                // A skipped file existed before: it is the user's, never deleted or extracted.
                entry.final_path = match outcome {
                    DownloadOutcome::Completed { path } => Some(path),
                    DownloadOutcome::Skipped { .. } => None,
                };
                entry.state = None;
                entry.status = LinkStatus::Finished;
                self.live.remove(&event.id);
                // Drops the finished entry from the queue (sends `Removed`, ignored below).
                self.scheduler.stop(event.id);
                self.post_process(package, link);
                // Rare and important: written right away.
                self.flush();
                LinkStatus::Finished
            }
            DownloadStatus::Removed => return,
        };
        self.packages[package].links[link].status = status;
        self.dirty_links.insert(event.id);
        self.changed = true;
    }

    /// The server now serves another size: stored as the expected one and the download leaves the
    /// queue, so a retry (or a restart) checks against the new size instead of failing for ever.
    fn take_new_size(&mut self, package: usize, link: usize, size: u64) {
        let entry = &mut self.packages[package].links[link];
        entry.item.size = Some(size);
        if let Some(variant) = entry.item.variants.get_mut(entry.item.selected) {
            variant.size = Some(size);
        }
        let id = entry.id;
        // The item is only written with its package.
        self.dirty.insert(self.packages[package].id);
        self.live.remove(&id);
        self.scheduler.stop(id);
    }

    /// A completion that crossed a "remove and delete files" is deleted now; `Removed` ends the wait.
    fn on_removed_download_event(&mut self, event: SchedulerEvent) {
        match event.status {
            DownloadStatus::Completed(DownloadOutcome::Completed { path })
                if self.pending_delete.contains(&event.id) =>
            {
                tokio::task::spawn_blocking(move || {
                    let _ = std::fs::remove_file(path);
                });
            }
            DownloadStatus::Removed => {
                self.pending_delete.remove(&event.id);
            }
            _ => {}
        }
    }

    /// Runs the post-processors for the finished download, then for its package if that is complete.
    fn post_process(&mut self, package: usize, link: usize) {
        let whole = self.claim_package(package);
        let package = self.packages[package].clone();
        self.spawn_post_processing(package, Some(link), whole);
    }

    /// Runs the package post-processing if the package just became complete (also after a restart
    /// that interrupted it).
    fn check_package(&mut self, id: PackageId) {
        let Some(index) = self.packages.iter().position(|package| package.id == id) else {
            return;
        };
        if self.claim_package(index) {
            let package = self.packages[index].clone();
            self.spawn_post_processing(package, None, true);
        }
    }

    /// Whether the package is complete and its post-processing has not run yet; marks it as running.
    fn claim_package(&mut self, index: usize) -> bool {
        let package = &self.packages[index];
        is_complete(package) && self.post_processed.insert(package.id)
    }

    /// A failed post-processing keeps the package, so the user sees what went wrong.
    fn on_post_processed(&mut self, id: PackageId, succeeded: bool) {
        self.post_processed_unsaved.push(id);
        self.post_processing_done.insert(id);
        self.changed = true;
        if succeeded && self.settings.finished_cleanup == FinishedCleanup::WhenPackageFinished {
            self.drop_finished(&HashSet::from([id]));
        }
        self.flush();
    }

    /// Only packages whose post-processing is done (so they were complete): a partly finished package
    /// keeps its finished links for its later extraction, and an interrupted one runs again. Links
    /// that never finished (failed when checked) stay.
    fn clean_up_at_start(&mut self) {
        let packages: HashSet<PackageId> = self
            .packages
            .iter()
            .filter(|package| self.post_processing_done.contains(&package.id))
            .map(|package| package.id)
            .collect();
        self.drop_finished(&packages);
        self.flush();
    }

    /// Takes the finished links out of these Downloads packages; a package left empty goes too.
    /// Files stay on disk, and finished links have no work data left to clean up.
    fn drop_finished(&mut self, packages: &HashSet<PackageId>) {
        let mut emptied = HashSet::new();
        for package in &mut self.packages {
            if package.list != PackageList::Downloads || !packages.contains(&package.id) {
                continue;
            }
            let before = package.links.len();
            package
                .links
                .retain(|link| link.status != LinkStatus::Finished);
            if package.links.is_empty() {
                emptied.insert(package.id);
            } else if package.links.len() != before {
                self.dirty.insert(package.id);
            }
        }
        self.packages
            .retain(|package| !emptied.contains(&package.id));
        for id in emptied {
            self.dirty.remove(&id);
            self.deleted.push(id);
        }
        self.changed = true;
    }

    fn spawn_post_processing(&self, package: Package, link: Option<usize>, whole: bool) {
        let (chain, outlet, processed) = (
            Arc::clone(&self.chain),
            self.outlet.clone(),
            self.processed.clone(),
        );
        tokio::spawn(async move {
            let mut result = Ok(());
            if let Some(link) = link {
                let finished = Finished::Download {
                    package: &package,
                    link: &package.links[link],
                };
                result = chain.run(&finished).await;
            }
            if whole {
                if result.is_ok() {
                    result = chain.run(&Finished::Package(&package)).await;
                }
                // Ran, also when it failed: a restart does not repeat a failed extraction.
                let _ = processed.send((package.id, result.is_ok()));
                if result.is_ok() {
                    outlet.emit(Event::PackageFinished(package.id));
                }
            }
            if let Err(error) = result {
                outlet.emit(Event::PostProcessFailed {
                    package: package.id,
                    reason: error.to_string(),
                });
            }
        });
    }

    fn publish(&mut self) {
        if let Some(snapshot) = snapshot::snapshot_if_changed(self) {
            self.snapshot.send_replace(Arc::new(snapshot));
            self.outlet.wake();
        }
    }

    /// Starts writing the changes in the background; one write at a time, a request during a write
    /// starts another one after it.
    fn flush(&mut self) {
        if self.flushing {
            self.flush_again = true;
            return;
        }
        let Some(batch) = persist::take_batch(self) else {
            return;
        };
        self.flushing = true;
        let (store, flushed) = (Arc::clone(&self.store), self.flushed.clone());
        tokio::spawn(async move {
            // The core stopped: nothing left to report to.
            let _ = flushed.send(persist::write(store, batch).await);
        });
    }

    fn on_flushed(&mut self, flushed: Flushed) {
        self.flushing = false;
        self.check_flushed(flushed);
        if std::mem::take(&mut self.flush_again) {
            self.flush();
        }
    }

    fn check_flushed(&mut self, flushed: Flushed) {
        if let Err(error) = &flushed.result {
            let error = error.clone();
            persist::mark_unsaved(self, flushed);
            self.emit(Event::StoreFailed(error));
        }
    }

    /// Stops the downloads (their status stays, so the next start resumes them), waits for a running
    /// write and writes everything else.
    async fn shutdown(mut self, mut receivers: Receivers) {
        for id in self.live.keys() {
            self.scheduler.stop(*id);
        }
        while let Ok((package, succeeded)) = receivers.processed.try_recv() {
            self.on_post_processed(package, succeeded);
        }
        if self.flushing
            && let Some(result) = receivers.flushed.recv().await
        {
            self.check_flushed(result);
        }
        if let Some(batch) = persist::take_batch(&mut self) {
            let result = persist::write(Arc::clone(&self.store), batch).await;
            self.check_flushed(result);
        }
    }

    fn emit(&self, event: Event) {
        self.outlet.emit(event);
    }

    fn take_id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id - 1
    }

    /// shortcut: linear scan per lookup; add an id → position index if 10k-link lists get slow.
    fn position(&self, id: LinkId) -> Option<(usize, usize)> {
        self.packages
            .iter()
            .enumerate()
            .find_map(|(index, package)| {
                let link = package.links.iter().position(|link| link.id == id)?;
                Some((index, link))
            })
    }
}

/// Every downloadable link is finished (links that failed while being checked don't count), and
/// there is at least one.
fn is_complete(package: &Package) -> bool {
    let mut downloadable = package
        .links
        .iter()
        .filter(|link| is_startable(link))
        .peekable();
    package.list == PackageList::Downloads
        && downloadable.peek().is_some()
        && downloadable.all(|link| link.status == LinkStatus::Finished)
}
