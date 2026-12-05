use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::stream::FuturesUnordered;
use rd_core::plugin::{ExtractError, ExtractorRegistry, ResolveCtx};
use rd_core::{MediaItem, Resolved, Settings, Transfer};
use rd_net::is_local_host;
use tokio::sync::Semaphore;
use url::Url;

use crate::normalized;

#[derive(Debug, Clone, Copy)]
pub struct PipelineLimits {
    /// Extractor runs at once, over all inputs.
    pub concurrency: usize,
    pub per_host: usize,
    /// Per extractor run.
    pub timeout: Duration,
    /// How many times `Resolved::Links` is followed from an input.
    pub max_depth: u32,
}

impl Default for PipelineLimits {
    fn default() -> Self {
        Self {
            concurrency: 8,
            per_host: 2,
            timeout: Duration::from_secs(30),
            max_depth: 2,
        }
    }
}

/// Everything one input URL resolved to.
#[derive(Debug)]
pub struct Resolution {
    pub input: Url,
    pub items: Vec<MediaItem>,
    /// Failures of the input or of links found under it.
    pub errors: Vec<(Url, ExtractError)>,
}

/// Resolver loop (02 B1): feeds URLs through the registry and follows `Resolved::Links` until only
/// items and errors are left. Share one pipeline (in an `Arc`) between inputs, so the limits are global.
/// Cancel an input by dropping its `resolve` future.
pub struct Pipeline {
    registry: ExtractorRegistry,
    settings: Arc<Settings>,
    limits: PipelineLimits,
    slots: Semaphore,
    host_slots: Mutex<HashMap<String, Arc<Semaphore>>>,
}

type Step = (Url, u32, Result<Resolved, ExtractError>);

impl Pipeline {
    pub fn new(
        registry: ExtractorRegistry,
        settings: Arc<Settings>,
        limits: PipelineLimits,
    ) -> Self {
        Self {
            registry,
            settings,
            slots: Semaphore::new(limits.concurrency),
            limits,
            host_slots: Mutex::new(HashMap::new()),
        }
    }

    /// Scans only the input page itself for links (R8 default).
    pub async fn resolve(&self, input: Url) -> Resolution {
        self.resolve_with_scan_depth(input, 1).await
    }

    /// `scan_depth` 2 also scans the pages found on the input page ("deep analyse", R8).
    pub async fn resolve_with_scan_depth(&self, input: Url, scan_depth: u32) -> Resolution {
        let mut seen = HashSet::from([normalized(&input)]);
        let mut pending = FuturesUnordered::new();
        pending.push(self.step(input.clone(), 0, scan_depth));
        let mut resolution = Resolution {
            input,
            items: Vec::new(),
            errors: Vec::new(),
        };
        while let Some((url, depth, result)) = pending.next().await {
            match result {
                Ok(Resolved::Items(items)) => {
                    for item in items {
                        match local_transfer_url(&item, &url) {
                            Some(local) => resolution
                                .errors
                                .push((local.clone(), ExtractError::LocalAddress)),
                            None => resolution.items.push(item),
                        }
                    }
                }
                Ok(Resolved::Links(links)) => {
                    for link in links {
                        if !seen.insert(normalized(&link)) {
                            continue;
                        }
                        if is_blocked(&link, &url) {
                            resolution.errors.push((link, ExtractError::LocalAddress));
                        } else if depth < self.limits.max_depth {
                            pending.push(self.step(link, depth + 1, scan_depth));
                        } else {
                            resolution.errors.push((link, ExtractError::DepthLimit));
                        }
                    }
                }
                Err(error) => resolution.errors.push((url, error)),
            }
        }
        resolution
    }

    async fn step(&self, url: Url, depth: u32, scan_depth: u32) -> Step {
        let result = self.run_extractors(&url, depth, scan_depth).await;
        (url, depth, result)
    }

    /// Matching extractors in priority order; `Unsupported` hands the URL to the next one.
    async fn run_extractors(
        &self,
        url: &Url,
        depth: u32,
        scan_depth: u32,
    ) -> Result<Resolved, ExtractError> {
        // Host slot first, so a busy host does not hold global slots while it waits.
        let host = self.host_slot(url);
        let (Ok(_host_permit), Ok(_permit)) = (host.acquire().await, self.slots.acquire().await)
        else {
            return Err(ExtractError::Network("resolver closed".to_owned()));
        };
        let ctx = ResolveCtx {
            settings: Arc::clone(&self.settings),
            depth,
            scan_depth,
        };
        for extractor in self.registry.matching(url) {
            let limit = extractor.timeout().unwrap_or(self.limits.timeout);
            match tokio::time::timeout(limit, extractor.resolve(url, &ctx)).await {
                Ok(Err(ExtractError::Unsupported)) => continue,
                Ok(result) => return result,
                Err(_) => {
                    return Err(ExtractError::Network(format!("no answer within {limit:?}")));
                }
            }
        }
        Err(ExtractError::Unsupported)
    }

    fn host_slot(&self, url: &Url) -> Arc<Semaphore> {
        let host = url.host_str().unwrap_or_default().to_owned();
        let mut slots = self
            .host_slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Drop hosts no run holds any more, so the map does not grow over the app's lifetime.
        slots.retain(|_, slot| Arc::strong_count(slot) > 1);
        let slot = slots
            .entry(host)
            .or_insert_with(|| Arc::new(Semaphore::new(self.limits.per_host)));
        Arc::clone(slot)
    }
}

/// SSRF guard (Q-313): a URL found on `found_on` must not reach into this machine or the LAN. The input
/// itself is never checked (the user chose it), and neither are links to the host it was found on, so
/// a page the user opened on their own NAS still works. "Allow anyway" adds a blocked URL as input.
/// shortcut: redirects are not checked (the shared client follows them, also to local hosts), neither
/// here nor at download time; add a redirect policy on a client used for found links if that matters.
fn is_blocked(url: &Url, found_on: &Url) -> bool {
    is_local_host(url) && url.host() != found_on.host()
}

/// The first local URL an extractor put into the item's variants, if any.
fn local_transfer_url<'a>(item: &'a MediaItem, found_on: &Url) -> Option<&'a Url> {
    let mut transfers: Vec<&Transfer> = item.variants.iter().map(|v| &v.transfer).collect();
    while let Some(transfer) = transfers.pop() {
        let url = match transfer {
            Transfer::Http { url } | Transfer::YtDlp { url, .. } => url,
            Transfer::Hls {
                master_or_media, ..
            } => master_or_media,
            Transfer::Dash { mpd, .. } => mpd,
            Transfer::Separate { video, audio } => {
                transfers.extend([video.as_ref(), audio.as_ref()]);
                continue;
            }
            Transfer::Other { .. } => continue,
        };
        if is_blocked(url, found_on) {
            return Some(url);
        }
    }
    None
}
