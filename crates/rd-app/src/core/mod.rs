//! The `Core` handle (03 "Runtime model"): commands in, events and snapshots out. UI-free, so the egui
//! app, the headless tests and a later CLI share it.

mod actor;
mod command;
mod compose;
mod files;
mod persist;
mod resolved;
mod snapshot;

use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

pub use crate::tools::ToolStatus;
pub use command::{AccountInput, AccountRefusal, Command, Event};
pub use compose::{CoreConfig, CoreError, Plugins, build_core};
pub use snapshot::{AccountView, LinkView, PackageView, Snapshot};

/// Handle to the running core. Never blocks: commands are queued, the snapshot is a cheap `Arc` clone.
pub struct Core {
    commands: mpsc::UnboundedSender<Command>,
    /// Bounded: a UI that never drains it loses the oldest events, not memory.
    events: broadcast::Receiver<Event>,
    repaint: Arc<Mutex<Option<command::RepaintCallback>>>,
    snapshot: watch::Receiver<Arc<Snapshot>>,
    task: JoinHandle<()>,
}

impl Core {
    pub fn send(&self, command: Command) {
        // Fails only after the core stopped, when nothing is left to do.
        let _ = self.commands.send(command);
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        Arc::clone(&self.snapshot.borrow())
    }

    /// For waiting on snapshot changes (`changed`, `wait_for`).
    pub fn watch(&self) -> watch::Receiver<Arc<Snapshot>> {
        self.snapshot.clone()
    }

    /// Called after every published snapshot and every event, from the core's threads: lets an
    /// immediate-mode UI sleep until something changed (e.g. `egui::Context::request_repaint`).
    pub fn set_repaint_callback(&self, callback: impl Fn() + Send + Sync + 'static) {
        *self.repaint.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(callback));
    }

    pub fn try_event(&mut self) -> Option<Event> {
        loop {
            match self.events.try_recv() {
                Ok(event) => return Some(event),
                // Dropped events are gone; the oldest kept one comes next.
                Err(TryRecvError::Lagged(_)) => {}
                Err(TryRecvError::Empty | TryRecvError::Closed) => return None,
            }
        }
    }

    pub async fn next_event(&mut self) -> Option<Event> {
        loop {
            match self.events.recv().await {
                Ok(event) => return Some(event),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    }

    /// Stops the downloads, writes all data and state, and ends the core. Downloads that were running
    /// resume at the next start.
    pub async fn shutdown(self) {
        drop(self.commands);
        // A panicked core has nothing left to save.
        let _ = self.task.await;
    }
}
