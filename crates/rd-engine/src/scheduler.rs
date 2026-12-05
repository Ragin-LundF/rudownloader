use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rd_core::plugin::{DownloadCtx, DownloadError, DownloadOutcome, DownloaderRegistry};
use rd_core::{LinkId, Transfer};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::AbortHandle;

use crate::awake::{KeepAwake, keep_awake};

/// Parallel download limits (R15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_parallel: usize,
    pub max_per_host: usize,
}

/// One item handed to the scheduler. `host` groups items for the per-host limit.
pub struct QueuedDownload {
    pub id: LinkId,
    pub host: String,
    pub transfer: Transfer,
    pub ctx: DownloadCtx,
    /// Use the guarded downloader of the protocol ([`rd_core::MediaItem::restricted`]).
    pub restricted: bool,
}

#[derive(Debug, Clone)]
pub enum DownloadStatus {
    Queued,
    Running,
    Paused,
    Completed(DownloadOutcome),
    /// Also an unknown protocol ([`DownloadError::Unsupported`]).
    Failed(Arc<DownloadError>),
    /// Sent once by [`Scheduler::stop`]; the id is unknown afterwards.
    Removed,
}

#[derive(Debug, Clone)]
pub struct SchedulerEvent {
    pub id: LinkId,
    pub status: DownloadStatus,
}

/// Download queue: starts queued items in order within the limits, picking each item's `Downloader`
/// by protocol key. Every status change is sent as a [`SchedulerEvent`]. Methods for unknown ids do
/// nothing.
#[derive(Clone)]
pub struct Scheduler {
    shared: Arc<Shared>,
}

struct Shared {
    /// Locked only after `state`, and only for the lookup.
    registry: Mutex<DownloaderRegistry>,
    runtime: Handle,
    events: UnboundedSender<SchedulerEvent>,
    state: Mutex<State>,
}

struct State {
    limits: Limits,
    entries: Vec<Entry>,
    /// Run `0` means "never launched", so a late result can't match a fresh entry.
    next_run: u64,
    awake: Option<KeepAwake>,
    /// The system refused the assertion; asked again only after the queue was idle.
    awake_refused: bool,
}

struct Entry {
    id: LinkId,
    host: String,
    transfer: Arc<Transfer>,
    ctx: Arc<DownloadCtx>,
    restricted: bool,
    status: DownloadStatus,
    /// Identifies the latest run, so a result of an older one is ignored.
    run: u64,
    task: Option<AbortHandle>,
}

impl Scheduler {
    /// Downloads run as tasks on `runtime`.
    pub fn new(
        registry: DownloaderRegistry,
        limits: Limits,
        runtime: Handle,
    ) -> (Self, UnboundedReceiver<SchedulerEvent>) {
        let (events, receiver) = unbounded_channel();
        let state = State {
            limits,
            entries: Vec::new(),
            next_run: 1,
            awake: None,
            awake_refused: false,
        };
        let shared = Shared {
            registry: Mutex::new(registry),
            runtime,
            events,
            state: Mutex::new(state),
        };
        let scheduler = Self {
            shared: Arc::new(shared),
        };
        (scheduler, receiver)
    }

    /// Queues the item at the end; an id that is already known is ignored.
    pub fn add(&self, download: QueuedDownload) {
        let mut state = self.state();
        // shortcut: linear scan per add, upgrade to an id→index map if adding 10k links gets slow.
        if state.entries.iter().any(|entry| entry.id == download.id) {
            return;
        }
        state.entries.push(Entry {
            id: download.id,
            host: download.host,
            transfer: Arc::new(download.transfer),
            ctx: Arc::new(download.ctx),
            restricted: download.restricted,
            status: DownloadStatus::Queued,
            run: 0,
            task: None,
        });
        self.emit(download.id, DownloadStatus::Queued);
        self.settle(&mut state);
    }

    /// Queues a paused or failed item again (resume, retry).
    pub fn start(&self, id: LinkId) {
        let mut state = self.state();
        let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == id) else {
            return;
        };
        if matches!(
            entry.status,
            DownloadStatus::Paused | DownloadStatus::Failed(_)
        ) {
            entry.status = DownloadStatus::Queued;
            self.emit(id, DownloadStatus::Queued);
        }
        self.settle(&mut state);
    }

    /// Starts the item now, ignoring the limits. It still counts against them for other items.
    pub fn force_start(&self, id: LinkId) {
        let mut state = self.state();
        let run = state.next_run;
        let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == id) else {
            return;
        };
        if matches!(
            entry.status,
            DownloadStatus::Running | DownloadStatus::Completed(_)
        ) {
            return;
        }
        if self.launch(entry, run) {
            state.next_run += 1;
        }
        self.settle(&mut state);
    }

    /// Aborts a running item; a paused item is not started until [`Self::start`].
    pub fn pause(&self, id: LinkId) {
        let mut state = self.state();
        let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == id) else {
            return;
        };
        if matches!(
            entry.status,
            DownloadStatus::Queued | DownloadStatus::Running
        ) {
            abort(entry);
            entry.status = DownloadStatus::Paused;
            self.emit(id, DownloadStatus::Paused);
        }
        self.settle(&mut state);
    }

    /// Aborts the item if running and removes it; its resume data stays in the `DownloadCtx`.
    pub fn stop(&self, id: LinkId) {
        let mut state = self.state();
        if let Some(at) = state.entries.iter().position(|entry| entry.id == id) {
            abort(&mut state.entries[at]);
            state.entries.remove(at);
            self.emit(id, DownloadStatus::Removed);
        }
        self.settle(&mut state);
    }

    /// Downloads started from now on use `registry` (e.g. built from new settings); running ones keep theirs.
    pub fn set_registry(&self, registry: DownloaderRegistry) {
        *self
            .shared
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = registry;
    }

    pub fn set_limits(&self, limits: Limits) {
        let mut state = self.state();
        state.limits = limits;
        self.settle(&mut state);
    }

    /// Starts queued items while the limits allow, then holds or releases the sleep assertion.
    fn settle(&self, state: &mut State) {
        let mut running = 0;
        let mut per_host: HashMap<String, usize> = HashMap::new();
        for entry in &state.entries {
            if matches!(entry.status, DownloadStatus::Running) {
                running += 1;
                *per_host.entry(entry.host.clone()).or_default() += 1;
            }
        }
        let limits = state.limits;
        for entry in &mut state.entries {
            if running >= limits.max_parallel {
                break;
            }
            let on_host = per_host.get(&entry.host).copied().unwrap_or(0);
            if !matches!(entry.status, DownloadStatus::Queued) || on_host >= limits.max_per_host {
                continue;
            }
            if self.launch(entry, state.next_run) {
                state.next_run += 1;
                running += 1;
                per_host.insert(entry.host.clone(), on_host + 1);
            }
        }
        if running == 0 {
            state.awake = None;
            state.awake_refused = false;
        } else if state.awake.is_none() && !state.awake_refused {
            state.awake = keep_awake();
            state.awake_refused = state.awake.is_none();
        }
    }

    /// Spawns the item's download; an unknown protocol fails the item instead. Returns whether it runs.
    fn launch(&self, entry: &mut Entry, run: u64) -> bool {
        let registry = self
            .shared
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let found = if entry.restricted {
            registry.get_guarded(entry.transfer.protocol())
        } else {
            registry.get(entry.transfer.protocol())
        };
        drop(registry);
        let downloader = match found {
            Ok(downloader) => downloader,
            Err(error) => {
                entry.status = DownloadStatus::Failed(Arc::new(error));
                self.emit(entry.id, entry.status.clone());
                return false;
            }
        };
        let scheduler = self.clone();
        let (id, transfer, ctx) = (
            entry.id,
            Arc::clone(&entry.transfer),
            Arc::clone(&entry.ctx),
        );
        let download = self
            .shared
            .runtime
            .spawn(async move { downloader.download(&transfer, &ctx).await });
        entry.task = Some(download.abort_handle());
        // A second task watches the download, so a panic still frees the slot.
        self.shared.runtime.spawn(async move {
            let result = match download.await {
                Ok(result) => result,
                Err(error) if error.is_panic() => Err(DownloadError::Panicked),
                // Aborted by pause or stop, which already updated the entry.
                Err(_) => return,
            };
            scheduler.finished(id, run, result);
        });
        entry.run = run;
        entry.status = DownloadStatus::Running;
        self.emit(entry.id, DownloadStatus::Running);
        true
    }

    /// A result that arrives right after a pause is still taken: the download did finish.
    fn finished(&self, id: LinkId, run: u64, result: Result<DownloadOutcome, DownloadError>) {
        let mut state = self.state();
        let Some(entry) = state
            .entries
            .iter_mut()
            .find(|entry| entry.id == id && entry.run == run)
        else {
            return;
        };
        entry.task = None;
        entry.status = match result {
            Ok(outcome) => DownloadStatus::Completed(outcome),
            Err(error) => DownloadStatus::Failed(Arc::new(error)),
        };
        self.emit(id, entry.status.clone());
        self.settle(&mut state);
    }

    fn emit(&self, id: LinkId, status: DownloadStatus) {
        // Nobody listening is fine: the state is kept here either way.
        let _ = self.shared.events.send(SchedulerEvent { id, status });
    }

    /// A poisoned lock is used as is: every change leaves the entries consistent before it can panic.
    fn state(&self) -> MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

fn abort(entry: &mut Entry) {
    if let Some(task) = entry.task.take() {
        task.abort();
    }
}
