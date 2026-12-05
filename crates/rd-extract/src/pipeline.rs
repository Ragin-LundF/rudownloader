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
    /// Failures of the input or of links found under it, with whether the URL is restricted
    /// ([`MediaItem::restricted`]), as its item would have been.
    pub errors: Vec<(Url, ExtractError, bool)>,
}

/// Resolver loop (02 B1): feeds URLs through the registry and follows `Resolved::Links` until only
/// items and errors are left. Share one pipeline (in an `Arc`) between inputs, so the limits are global.
/// Cancel an input by dropping its `resolve` future.
pub struct Pipeline {
    registry: ExtractorRegistry,
    guarded: ExtractorRegistry,
    settings: Arc<Settings>,
    limits: PipelineLimits,
    slots: Semaphore,
    host_slots: Mutex<HashMap<String, Arc<Semaphore>>>,
}

/// One extractor run of the resolver loop.
struct Step {
    url: Url,
    depth: u32,
    restricted: bool,
    result: Result<Resolved, ExtractError>,
}

impl Pipeline {
    /// `guarded` resolves restricted links (found ones, Q-313): the same extractors as `registry`,
    /// built on the guarded client.
    pub fn new(
        registry: ExtractorRegistry,
        guarded: ExtractorRegistry,
        settings: Arc<Settings>,
        limits: PipelineLimits,
    ) -> Self {
        Self {
            registry,
            guarded,
            settings,
            slots: Semaphore::new(limits.concurrency),
            limits,
            host_slots: Mutex::new(HashMap::new()),
        }
    }

    /// Scans only the input page itself for links (R8 default).
    pub async fn resolve(&self, input: Url) -> Resolution {
        self.resolve_with_scan_depth(input, 1, false).await
    }

    /// `scan_depth` 2 also scans the pages found on the input page ("deep analyse", R8). A
    /// `restricted` input (a found link checked again) stays restricted, and is blocked when local.
    pub async fn resolve_with_scan_depth(
        &self,
        input: Url,
        scan_depth: u32,
        restricted: bool,
    ) -> Resolution {
        let mut resolution = Resolution {
            input: input.clone(),
            items: Vec::new(),
            errors: Vec::new(),
        };
        if restricted && is_local_host(&input) {
            let error = (input, ExtractError::LocalAddress, true);
            resolution.errors.push(error);
            return resolution;
        }
        let mut seen = HashSet::from([normalized(&input)]);
        let mut pending = FuturesUnordered::new();
        pending.push(self.step(input, 0, restricted, scan_depth));
        while let Some(Step {
            url,
            depth,
            restricted,
            result,
        }) = pending.next().await
        {
            match result {
                Ok(Resolved::Items(items)) => {
                    for mut item in items {
                        let transfers = transfer_urls(&item);
                        if let Some(local) = transfers.iter().find(|t| is_blocked(t, &url)) {
                            let local = (*local).clone();
                            let error = (local, ExtractError::LocalAddress, true);
                            resolution.errors.push(error);
                            continue;
                        }
                        let found = transfers.iter().any(|t| is_restricted(t, &url));
                        item.restricted = restricted || found;
                        resolution.items.push(item);
                    }
                }
                Ok(Resolved::Links(links)) => {
                    for link in links {
                        if !seen.insert(normalized(&link)) {
                            continue;
                        }
                        let restricted = restricted || is_restricted(&link, &url);
                        if is_blocked(&link, &url) {
                            let error = (link, ExtractError::LocalAddress, true);
                            resolution.errors.push(error);
                        } else if depth < self.limits.max_depth {
                            pending.push(self.step(link, depth + 1, restricted, scan_depth));
                        } else {
                            let error = (link, ExtractError::DepthLimit, restricted);
                            resolution.errors.push(error);
                        }
                    }
                }
                Err(error) => resolution.errors.push((url, error, restricted)),
            }
        }
        resolution
    }

    async fn step(&self, url: Url, depth: u32, restricted: bool, scan_depth: u32) -> Step {
        let registry = if restricted {
            &self.guarded
        } else {
            &self.registry
        };
        let result = self.run_extractors(registry, &url, depth, scan_depth).await;
        Step {
            url,
            depth,
            restricted,
            result,
        }
    }

    /// Matching extractors in priority order; `Unsupported` hands the URL to the next one.
    async fn run_extractors(
        &self,
        registry: &ExtractorRegistry,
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
        for extractor in registry.matching(url) {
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
fn is_blocked(url: &Url, found_on: &Url) -> bool {
    is_local_host(url) && !same_host(url, found_on)
}

/// Whether a URL from `found_on` is resolved and downloaded with the guarded client: every found URL
/// except the page itself and links to the same local host (which [`is_blocked`] lets through).
/// The guarded client also refuses local addresses behind names, redirects and manifest entries.
fn is_restricted(url: &Url, found_on: &Url) -> bool {
    normalized(url) != normalized(found_on) && !(is_local_host(url) && same_host(url, found_on))
}

/// Ports are ignored: the user chose that host, so another service on it is theirs as well.
fn same_host(url: &Url, other: &Url) -> bool {
    url.host() == other.host()
}

/// Every URL the item's variants download from.
fn transfer_urls(item: &MediaItem) -> Vec<&Url> {
    let mut urls = Vec::new();
    let mut transfers: Vec<&Transfer> = item.variants.iter().map(|v| &v.transfer).collect();
    while let Some(transfer) = transfers.pop() {
        match transfer {
            Transfer::Http { url } | Transfer::YtDlp { url, .. } => urls.push(url),
            Transfer::Hls {
                master_or_media, ..
            } => urls.push(master_or_media),
            Transfer::Dash { mpd, .. } => urls.push(mpd),
            Transfer::Separate { video, audio } => {
                transfers.extend([video.as_ref(), audio.as_ref()])
            }
            Transfer::Other { .. } => {}
        }
    }
    urls
}
