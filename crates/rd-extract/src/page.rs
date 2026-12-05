use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

use async_trait::async_trait;
use encoding_rs::{Encoding, UTF_8};
use rd_core::Resolved;
use rd_core::plugin::{ExtractError, Extractor, ResolveCtx};
use rd_net::Client;
use rd_net::reqwest::Response;
use rd_net::reqwest::header::CONTENT_TYPE;
use regex::{Captures, Regex};
use scraper::{ElementRef, Html};
use url::Url;

use crate::generic::check_status;
use crate::normalized;

const MAX_PAGE_BYTES: usize = 5 * 1024 * 1024;
const MEDIA_EXTENSIONS: [&str; 25] = [
    "m3u8", "mpd", "mp4", "m4v", "mkv", "webm", "mov", "avi", "flv", "mp3", "m4a", "aac", "ogg",
    "opus", "flac", "wav", "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "iso",
];
const OPEN_GRAPH_MEDIA: [&str; 6] = [
    "og:video",
    "og:video:url",
    "og:video:secure_url",
    "og:audio",
    "og:audio:url",
    "og:audio:secure_url",
];

/// Absolute URLs in script text; [`has_media_extension`] then keeps the media ones.
static SCRIPT_URL: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s"'<>\\]+"#).ok());
/// A JSON-LD `contentUrl` value: one string or an array of strings.
static CONTENT_URL: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#""contentUrl"\s*:\s*("[^"]*"|\[[^\]]*\])"#).ok());
static QUOTED: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r#""([^"]+)""#).ok());
static JSON_ESCAPE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\\(?:/|u([0-9a-fA-F]{4}))").ok());

/// Scans HTML pages for media and archive links (02 B4 step 3) and returns them as `Resolved::Links`,
/// so the pipeline resolves each one (a found `.m3u8` by the HLS step, a found page by yt-dlp).
///
/// Sits below the generic probe (which leaves pages alone) and below the yt-dlp fallback (-200), so
/// yt-dlp is asked first when enabled and the scan runs only when nothing above handled the page.
pub struct PageScanExtractor {
    client: Client,
}

impl PageScanExtractor {
    pub const PRIORITY: i32 = -300;

    pub fn new(client: Client) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Extractor for PageScanExtractor {
    fn id(&self) -> &'static str {
        "page-scan"
    }

    fn patterns(&self) -> &[&'static str] {
        &["^https?://"]
    }

    fn priority(&self) -> i32 {
        Self::PRIORITY
    }

    async fn resolve(&self, url: &Url, ctx: &ResolveCtx) -> Result<Resolved, ExtractError> {
        // Only pages above `ctx.scan_depth` are scanned (02 B4 step 3).
        if ctx.depth >= ctx.scan_depth {
            return Err(ExtractError::Unsupported);
        }
        // shortcut: fetches the page a second time after the generic probe; hand the probe's body over
        // if the extra request ever matters.
        let response = self
            .client
            .get(url.clone())
            .send()
            .await
            .map_err(|error| ExtractError::Network(error.to_string()))?;
        check_status(response.status())?;
        if !is_html(&response) {
            return Err(ExtractError::Unsupported);
        }
        let page_url = response.url().clone();
        let html = read_capped(response).await?;
        let links = page_links(&html, &page_url);
        if links.is_empty() {
            return Err(ExtractError::Unsupported);
        }
        Ok(Resolved::Links(links))
    }
}

/// HTML, XHTML, or no content type at all (the generic probe already ruled out files).
fn is_html(response: &Response) -> bool {
    let Some(value) = response.headers().get(CONTENT_TYPE) else {
        return true;
    };
    let essence = String::from_utf8_lossy(value.as_bytes())
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(essence.as_str(), "text/html" | "application/xhtml+xml")
}

/// The first [`MAX_PAGE_BYTES`] of the body, decoded with the Content-Type charset (UTF-8 if none
/// or unknown); the rest is never read.
pub(crate) async fn read_capped(mut response: Response) -> Result<String, ExtractError> {
    let encoding = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(charset)
        .and_then(|label| Encoding::for_label(label.as_bytes()))
        .unwrap_or(UTF_8);
    let mut body = Vec::new();
    while body.len() < MAX_PAGE_BYTES {
        let chunk = response
            .chunk()
            .await
            .map_err(|error| ExtractError::Network(error.to_string()))?;
        let Some(chunk) = chunk else { break };
        body.extend_from_slice(&chunk);
    }
    body.truncate(MAX_PAGE_BYTES);
    Ok(encoding.decode(&body).0.into_owned())
}

fn charset(content_type: &str) -> Option<&str> {
    content_type.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches('"'))
    })
}

/// Media and archive candidates of a page, resolved against `<base href>` or the page URL, without
/// duplicates, in page order.
fn page_links(html: &str, page_url: &Url) -> Vec<Url> {
    let document = Html::parse_document(html);
    let elements = || {
        document
            .root_element()
            .descendants()
            .filter_map(ElementRef::wrap)
    };
    let base = elements()
        .find_map(|element| (element.value().name() == "base").then(|| element.attr("href"))?)
        .and_then(|href| page_url.join(href).ok())
        .unwrap_or_else(|| page_url.clone());
    let join = |reference: &str| base.join(reference.trim()).ok();
    let mut found = Vec::new();
    for element in elements() {
        let attr = |name| element.attr(name).and_then(join);
        match element.value().name() {
            "video" | "audio" | "source" => found.extend(attr("src")),
            "a" => found.extend(attr("href").filter(has_media_extension)),
            "meta"
                if element
                    .attr("property")
                    .is_some_and(|property| OPEN_GRAPH_MEDIA.contains(&property)) =>
            {
                found.extend(attr("content"));
            }
            "script" if element.attr("src").is_none() => {
                let text = element.text().collect::<String>();
                found.extend(script_links(&json_unescaped(&text), &base));
            }
            _ => {}
        }
    }
    let mut seen = HashSet::from([normalized(page_url)]);
    found
        .into_iter()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .filter(|url| seen.insert(normalized(url)))
        .collect()
}

fn has_media_extension(url: &Url) -> bool {
    url.path().rsplit_once('.').is_some_and(|(_, extension)| {
        MEDIA_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str())
    })
}

/// Decodes the JSON escapes `\/` and `\uXXXX`, except quotes and backslashes (they would end the
/// string early for the regexes).
fn json_unescaped(text: &str) -> Cow<'_, str> {
    let Some(regex) = JSON_ESCAPE.as_ref() else {
        return Cow::Borrowed(text);
    };
    regex.replace_all(text, |captures: &Captures| {
        let decoded = captures
            .get(1)
            .and_then(|hex| u32::from_str_radix(hex.as_str(), 16).ok())
            .map_or(Some('/'), char::from_u32)
            .filter(|decoded| !matches!(decoded, '"' | '\\'));
        decoded.map_or_else(|| captures[0].to_owned(), String::from)
    })
}

/// Absolute media URLs in inline script text, plus JSON-LD `contentUrl` values of any form.
fn script_links(text: &str, base: &Url) -> Vec<Url> {
    let media = SCRIPT_URL
        .iter()
        .flat_map(|regex| regex.find_iter(text))
        .filter_map(|found| Url::parse(found.as_str()).ok())
        .filter(has_media_extension);
    let content = CONTENT_URL
        .iter()
        .flat_map(|regex| regex.captures_iter(text))
        .filter_map(|captures| captures.get(1))
        .flat_map(|value| {
            QUOTED
                .iter()
                .flat_map(move |regex| regex.captures_iter(value.as_str()))
        })
        .filter_map(|captures| base.join(captures.get(1)?.as_str().trim()).ok());
    media.chain(content).collect()
}
