//! Batched database writes (03 "Persistence"): every 2 s and on pause, remove, completion and exit,
//! never per byte. A batch is written on a blocking thread while the actor goes on.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rd_core::{Link, LinkId, Package, PackageId, Settings};
use rd_store::{Store, StoreError};

use super::actor::{Actor, lock};

/// What one flush writes: changed packages as a whole, other changed links one by one.
pub(super) struct Batch {
    deleted: Vec<PackageId>,
    packages: Vec<Package>,
    links: Vec<Link>,
    post_processed: Vec<PackageId>,
}

/// The ids of a written batch, to mark them again when writing failed.
pub(super) struct Flushed {
    deleted: Vec<PackageId>,
    packages: Vec<PackageId>,
    links: Vec<LinkId>,
    post_processed: Vec<PackageId>,
    pub result: Result<(), String>,
}

/// Takes everything that changed since the last batch; `None` when nothing did.
pub(super) fn take_batch(actor: &mut Actor) -> Option<Batch> {
    take_live_states(actor);
    let dirty = std::mem::take(&mut actor.dirty);
    let dirty_links = std::mem::take(&mut actor.dirty_links);
    let batch = Batch {
        deleted: std::mem::take(&mut actor.deleted),
        post_processed: std::mem::take(&mut actor.post_processed_unsaved),
        packages: actor
            .packages
            .iter()
            .filter(|package| dirty.contains(&package.id))
            .cloned()
            .collect(),
        links: actor
            .packages
            .iter()
            .filter(|package| !dirty.contains(&package.id))
            .flat_map(|package| &package.links)
            .filter(|link| dirty_links.contains(&link.id))
            .cloned()
            .collect(),
    };
    let empty = batch.deleted.is_empty()
        && batch.packages.is_empty()
        && batch.links.is_empty()
        && batch.post_processed.is_empty();
    (!empty).then_some(batch)
}

/// Writes the batch in one go; packages first, so their links exist for the link updates.
pub(super) async fn write(store: Arc<Mutex<Store>>, batch: Batch) -> Flushed {
    let ids = Flushed {
        deleted: batch.deleted.clone(),
        packages: batch.packages.iter().map(|package| package.id).collect(),
        links: batch.links.iter().map(|link| link.id).collect(),
        post_processed: batch.post_processed.clone(),
        result: Ok(()),
    };
    let written = tokio::task::spawn_blocking(move || -> Result<(), StoreError> {
        let mut store = lock(&store);
        for id in &batch.deleted {
            store.delete_package(*id)?;
        }
        store.save_packages(&batch.packages)?;
        store.update_links(&batch.links)?;
        for id in &batch.post_processed {
            store.mark_post_processed(*id)?;
        }
        Ok(())
    })
    .await;
    let result = match written {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(panic) => Err(panic.to_string()),
    };
    Flushed { result, ..ids }
}

/// Marks the batch's changes again after a failed write, so the next flush tries again.
pub(super) fn mark_unsaved(actor: &mut Actor, flushed: Flushed) {
    actor.deleted.extend(flushed.deleted);
    actor.dirty.extend(flushed.packages);
    actor.dirty_links.extend(flushed.links);
    actor.post_processed_unsaved.extend(flushed.post_processed);
}

/// Copies the engine's resume data into the links and marks the changed ones. The engine only
/// publishes state after the data is on disk, so what is stored never claims bytes the part file lacks.
fn take_live_states(actor: &mut Actor) {
    for link in actor
        .packages
        .iter_mut()
        .flat_map(|package| &mut package.links)
    {
        let Some(live) = actor.live.get(&link.id) else {
            continue;
        };
        let current = lock(&live.state).clone();
        if current != link.state {
            link.state = current;
            actor.dirty_links.insert(link.id);
        }
    }
}

pub(super) async fn save_settings(path: &Path, settings: &Settings) -> Result<(), String> {
    let (path, settings) = (path.to_path_buf(), settings.clone());
    match tokio::task::spawn_blocking(move || rd_store::save_settings(&path, &settings)).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(panic) => Err(panic.to_string()),
    }
}
