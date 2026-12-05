use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use regex::RegexSet;
use url::Url;

use crate::{Resolved, Settings, Variant};

/// Turns a URL into more links or final items (02 B2).
#[async_trait]
pub trait Extractor: Send + Sync {
    fn id(&self) -> &'static str;
    /// URL regexes, compiled once into the registry's `RegexSet`.
    fn patterns(&self) -> &[&'static str];
    /// Higher runs first: site extractors > yt-dlp > generic.
    fn priority(&self) -> i32 {
        0
    }
    /// Time limit per run; `None` uses the pipeline's default.
    fn timeout(&self) -> Option<Duration> {
        None
    }
    async fn resolve(&self, url: &Url, ctx: &ResolveCtx) -> Result<Resolved, ExtractError>;
}

/// Lists the streams of a manifest (HLS playlist or DASH MPD) as variants, best first, and
/// refuses DRM-protected ones. Lets the generic extractor use a media crate without depending on it.
#[async_trait]
pub trait ManifestProbe: Send + Sync {
    async fn variants(&self, url: &Url) -> Result<Vec<Variant>, ExtractError>;
}

pub struct ResolveCtx {
    pub settings: Arc<Settings>,
    pub depth: u32,
    /// Pages at a smaller depth are scanned for links: 1 = only the added URL, 2 = "deep analyse" (R8).
    pub scan_depth: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error("offline")]
    Offline,
    #[error("DRM-protected ({scheme}), not supported")]
    Drm { scheme: String },
    #[error("login needed")]
    NeedsLogin,
    #[error("not available in this country")]
    GeoBlocked,
    #[error("unsupported")]
    Unsupported,
    #[error("network error: {0}")]
    Network(String),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("link depth limit reached")]
    DepthLimit,
    /// A found link points to this machine or the local network (SSRF guard, Q-313).
    #[error("blocked: local address")]
    LocalAddress,
}

pub struct ExtractorRegistry {
    extractors: Vec<Arc<dyn Extractor>>,
    patterns: RegexSet,
    /// Index into `extractors` for every pattern in `patterns`.
    owner_of_pattern: Vec<usize>,
}

impl ExtractorRegistry {
    pub fn new(extractors: Vec<Arc<dyn Extractor>>) -> Result<Self, regex::Error> {
        let (owner_of_pattern, sources): (Vec<usize>, Vec<&str>) = extractors
            .iter()
            .enumerate()
            .flat_map(|(index, extractor)| extractor.patterns().iter().map(move |p| (index, *p)))
            .unzip();
        let patterns = RegexSet::new(sources)?;
        Ok(Self {
            extractors,
            patterns,
            owner_of_pattern,
        })
    }

    /// Extractors whose patterns match `url`, highest priority first.
    pub fn matching(&self, url: &Url) -> Vec<Arc<dyn Extractor>> {
        let mut owners: Vec<usize> = self
            .patterns
            .matches(url.as_str())
            .into_iter()
            .map(|pattern| self.owner_of_pattern[pattern])
            .collect();
        owners.dedup();
        let mut found: Vec<Arc<dyn Extractor>> = owners
            .into_iter()
            .map(|index| Arc::clone(&self.extractors[index]))
            .collect();
        found.sort_by_key(|extractor| std::cmp::Reverse(extractor.priority()));
        found
    }
}
