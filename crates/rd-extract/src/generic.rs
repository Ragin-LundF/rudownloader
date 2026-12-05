use std::sync::Arc;

use async_trait::async_trait;
use rd_core::plugin::{ExtractError, Extractor, ManifestProbe, ResolveCtx};
use rd_core::{MediaItem, Resolved, Transfer, Variant};
use rd_net::Client;
use rd_net::reqwest::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG,
    HeaderMap, RANGE,
};
use rd_net::reqwest::{Response, StatusCode};
use url::Url;

use crate::file_name::{Disposition, file_name};

const MIB: u64 = 1024 * 1024;
const HLS_TYPES: [&str; 4] = [
    "application/vnd.apple.mpegurl",
    "application/x-mpegurl",
    "audio/mpegurl",
    "audio/x-mpegurl",
];

/// Fallback for every http(s) URL (02 B4): one `GET` with `Range: bytes=0-`, classified by its headers.
///
/// Redirects are followed by the shared client (reqwest's default policy: at most 10 hops, cookies
/// kept, credentials dropped across origins); classification uses the final URL.
pub struct GenericExtractor {
    client: Client,
    hls: Arc<dyn ManifestProbe>,
    dash: Arc<dyn ManifestProbe>,
}

impl GenericExtractor {
    /// Below every other extractor, so site extractors and the yt-dlp host list win.
    pub const PRIORITY: i32 = -100;

    /// `hls` and `dash` list the variants of HLS playlists and DASH MPDs (rd-media's probes, passed in
    /// by the composition root).
    pub fn new(client: Client, hls: Arc<dyn ManifestProbe>, dash: Arc<dyn ManifestProbe>) -> Self {
        Self { client, hls, dash }
    }
}

#[async_trait]
impl Extractor for GenericExtractor {
    fn id(&self) -> &'static str {
        "generic"
    }

    fn patterns(&self) -> &[&'static str] {
        &["^https?://"]
    }

    fn priority(&self) -> i32 {
        Self::PRIORITY
    }

    async fn resolve(&self, url: &Url, _ctx: &ResolveCtx) -> Result<Resolved, ExtractError> {
        let response = self
            .client
            .get(url.clone())
            .header(RANGE, "bytes=0-")
            .send()
            .await
            .map_err(rd_net::transfer::extract_error)?;
        check_status(response.status())?;
        let probe = Probe::from_response(&response);
        let item = match probe.kind() {
            // shortcut: the probes fetch the manifest again instead of reading this response's body;
            // pass the body if the extra request ever matters.
            Kind::Hls => probe.manifest_item(url, self.hls.variants(url).await?),
            Kind::Dash => probe.manifest_item(url, self.dash.variants(url).await?),
            Kind::File => probe.file_item(url),
            // Pages go on to the yt-dlp fallback (-200), then to `PageScanExtractor` (-300).
            Kind::Page => return Err(ExtractError::Unsupported),
        };
        Ok(Resolved::Items(vec![item]))
    }
}

pub(crate) fn check_status(status: StatusCode) -> Result<(), ExtractError> {
    match status.as_u16() {
        // 416: `bytes=0-` on an empty file.
        200 | 206 | 416 => Ok(()),
        401 | 403 => Err(ExtractError::NeedsLogin),
        404 | 410 => Err(ExtractError::Offline),
        _ => Err(ExtractError::Network(format!("HTTP {status}"))),
    }
}

enum Kind {
    Hls,
    Dash,
    File,
    Page,
}

/// What the probe response's headers say.
struct Probe {
    final_url: Url,
    /// Lowercase, without parameters.
    content_type: Option<String>,
    /// Full size, also for a 206 answer.
    size: Option<u64>,
    ranges: bool,
    strong_etag: bool,
    disposition: Option<Disposition>,
    /// 416 answer: an empty file.
    empty: bool,
}

impl Probe {
    fn from_response(response: &Response) -> Self {
        let headers = response.headers();
        let text = |name| header_text(headers, name);
        let partial = response.status() == StatusCode::PARTIAL_CONTENT;
        let empty = response.status() == StatusCode::RANGE_NOT_SATISFIABLE;
        let range_total =
            || text(CONTENT_RANGE).and_then(|range| range.rsplit_once('/')?.1.trim().parse().ok());
        let size = if partial {
            range_total()
        } else if empty {
            Some(range_total().unwrap_or(0))
        } else {
            text(CONTENT_LENGTH).and_then(|length| length.trim().parse().ok())
        };
        Self {
            final_url: response.url().clone(),
            content_type: text(CONTENT_TYPE).and_then(|value| {
                let essence = value.split(';').next()?.trim().to_ascii_lowercase();
                (!essence.is_empty()).then_some(essence)
            }),
            size,
            ranges: partial
                || text(ACCEPT_RANGES).is_some_and(|value| value.eq_ignore_ascii_case("bytes")),
            strong_etag: text(ETAG).is_some_and(|etag| !etag.starts_with("W/")),
            disposition: text(CONTENT_DISPOSITION).map(|value| Disposition::parse(&value)),
            empty,
        }
    }

    /// The rules of JD2's `looksLikeDownloadableContent` (02 A3), ported.
    fn kind(&self) -> Kind {
        let path = self.final_url.path().to_ascii_lowercase();
        let content_type = self.content_type.as_deref();
        if content_type.is_some_and(|ct| HLS_TYPES.contains(&ct)) || path.ends_with(".m3u8") {
            Kind::Hls
        } else if content_type == Some("application/dash+xml") || path.ends_with(".mpd") {
            Kind::Dash
        } else if self.empty || self.looks_like_file(&path) {
            Kind::File
        } else {
            Kind::Page
        }
    }

    fn looks_like_file(&self, path: &str) -> bool {
        let html = matches!(
            self.content_type.as_deref(),
            Some("text/html" | "application/xhtml+xml")
        );
        if let Some(disposition) = &self.disposition {
            let html_name = disposition.file_name.as_ref().is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                name.ends_with(".html") || name.ends_with(".htm")
            });
            if !(disposition.inline && (html || html_name)) {
                return true;
            }
        }
        let size = self.size.unwrap_or(0);
        let Some(content_type) = self.content_type.as_deref() else {
            return (size > 0 && (self.strong_etag || self.ranges)) || size > 2 * MIB;
        };
        // Not `contains("xml")`: Office types (`…openxmlformats…`) are files.
        let textual = content_type.starts_with("text/")
            || content_type.ends_with("/xml")
            || content_type.ends_with("+xml")
            || content_type.contains("json")
            || content_type.contains("javascript");
        let media_type = ["application/", "audio/", "video/", "image/"]
            .iter()
            .any(|prefix| content_type.starts_with(prefix));
        (media_type && !textual)
            || content_type == "binary/octet-stream"
            || (!textual && size > 0)
            || (content_type == "text/plain" && (path.ends_with(".epub") || path.ends_with(".srt")))
    }

    fn file_item(&self, url: &Url) -> MediaItem {
        let name = file_name(
            self.disposition.as_ref().and_then(|d| d.file_name.clone()),
            &self.final_url,
            self.content_type.as_deref(),
        );
        let container = name
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase())
            .unwrap_or_default();
        let variant = Variant {
            label: container.clone(),
            transfer: Transfer::Http { url: url.clone() },
            height: None,
            bitrate: None,
            codecs: None,
            container,
            size: self.size,
            audio_only: false,
        };
        item(url, name, self.size, vec![variant])
    }

    /// One item for a manifest with its streams as variants; the downloader remuxes to mp4.
    fn manifest_item(&self, url: &Url, variants: Vec<Variant>) -> MediaItem {
        let name = file_name(None, &self.final_url, None);
        let stem = name
            .rsplit_once('.')
            .map_or(name.as_str(), |(stem, _)| stem);
        let size = variants.first().and_then(|variant| variant.size);
        item(url, format!("{stem}.mp4"), size, variants)
    }
}

fn header_text(headers: &HeaderMap, name: rd_net::reqwest::header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
}

fn item(url: &Url, file_name: String, size: Option<u64>, variants: Vec<Variant>) -> MediaItem {
    let title = file_name
        .rsplit_once('.')
        .map_or(file_name.as_str(), |(stem, _)| stem)
        .to_owned();
    MediaItem {
        source_url: url.clone(),
        title,
        file_name,
        size,
        variants,
        selected: 0,
        package_hint: None,
        headers: Vec::new(),
        restricted: false,
    }
}
