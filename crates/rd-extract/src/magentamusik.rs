use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use rd_core::plugin::{ExtractError, Extractor, ManifestProbe, ResolveCtx};
use rd_core::{MediaItem, Resolved, Variant};
use rd_net::Client;
use regex::Regex;
use serde_json::Value;
use url::Url;

use crate::file_name::file_name;
use crate::generic::check_status;
use crate::page::read_capped;

/// Telekom's player API; `<video id>/Main%20Movie` is appended. `58935` is a player id that may change.
const PLAYER_API: &str = "https://wcps.t-online.de/cvss/magentamusic/vodclient/v2/player/58935/";
const CHANGED: &str = "MagentaMusik changed its API";

/// Video pages end in `-<video id>`; pages without it carry the id in the player config.
static ID_IN_URL: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"-(\d{10,})/?$").ok());
static ID_IN_PAGE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#""assetId"\s*:\s*"(?:DMM_MOVIE_)?(\d{10,})""#).ok());
/// DRM system names; a bare `drm` only as its own word (band names may contain the letters).
static DRM_MARKER: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)widevine|playready|fairplay|(?:^|[^a-z])(drm)(?:[^a-z]|$)").ok()
});
static SMIL_SRC: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"<media\b[^>]*\ssrc="([^"]+)""#).ok());
static SMIL_PARAM_VALUE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"<param\b[^>]*\svalue="([^"]*)""#).ok());

/// magentamusik.de concerts (02 A5, B9): page → video id → player API → SMIL → HLS master → variants.
/// Clean-room from the observed public responses.
pub struct MagentaMusikExtractor {
    client: Client,
    hls: Arc<dyn ManifestProbe>,
    player_api: Url,
}

impl MagentaMusikExtractor {
    /// Above the yt-dlp host list (-50) and the generic probe (-100).
    pub const PRIORITY: i32 = 0;

    pub fn new(client: Client, hls: Arc<dyn ManifestProbe>) -> Result<Self, url::ParseError> {
        Ok(Self::with_player_api(client, hls, Url::parse(PLAYER_API)?))
    }

    /// `player_api` ends in `/`; tests point it to a local server.
    pub fn with_player_api(client: Client, hls: Arc<dyn ManifestProbe>, player_api: Url) -> Self {
        Self {
            client,
            hls,
            player_api,
        }
    }

    async fn video_id(&self, url: &Url) -> Result<String, ExtractError> {
        if let Some(id) = first_capture(&ID_IN_URL, url.path()) {
            return Ok(id);
        }
        let page = self.get_text(url.clone()).await?;
        // No player on the page (artist, collection, genre pages): let the next extractor try.
        first_capture(&ID_IN_PAGE, &page).ok_or(ExtractError::Unsupported)
    }

    async fn get_text(&self, url: Url) -> Result<String, ExtractError> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(rd_net::transfer::extract_error)?;
        check_status(response.status())?;
        read_capped(response).await
    }

    /// The variants of one representation; none for non-HLS ones, `Drm` for protected ones.
    async fn variants(&self, representation: &Value) -> Result<Vec<Variant>, ExtractError> {
        check_representation_drm(representation)?;
        if representation.get("type").and_then(Value::as_str) != Some("HlsStreaming") {
            return Ok(Vec::new());
        }
        let master = self.master_url(representation).await?;
        self.hls.variants(&master).await
    }

    /// The HLS master named by a representation's SMIL document.
    async fn master_url(&self, representation: &Value) -> Result<Url, ExtractError> {
        let smil_url = representation
            .pointer("/contentPackages/0/media/href")
            .and_then(Value::as_str)
            .ok_or_else(|| changed("no media link"))?;
        let smil_url = Url::parse(smil_url).map_err(|_| changed("bad media link"))?;
        let smil = self.get_text(smil_url.clone()).await?;
        if let Some(regex) = SMIL_PARAM_VALUE.as_ref() {
            for captures in regex.captures_iter(&smil) {
                check_drm(&captures[1])?;
            }
        }
        let src = first_capture(&SMIL_SRC, &smil).ok_or_else(|| changed("no stream in SMIL"))?;
        smil_url
            .join(&src.replace("&amp;", "&"))
            .map_err(|_| changed("bad stream link"))
    }
}

#[async_trait]
impl Extractor for MagentaMusikExtractor {
    fn id(&self) -> &'static str {
        "magentamusik"
    }

    fn patterns(&self) -> &[&'static str] {
        &[r"^https?://(?:www\.)?(?:magentamusik|magenta-musik-360)\.de/[^?#]+"]
    }

    fn priority(&self) -> i32 {
        Self::PRIORITY
    }

    async fn resolve(&self, url: &Url, _ctx: &ResolveCtx) -> Result<Resolved, ExtractError> {
        let id = self.video_id(url).await?;
        let api_url = self
            .player_api
            .join(&format!("{id}/Main%20Movie"))
            .map_err(|error| ExtractError::Parse(error.to_string()))?;
        let api: Value = serde_json::from_str(&self.get_text(api_url).await?)
            .map_err(|_| changed("player answer is not JSON"))?;
        let feature = api
            .pointer("/content/feature")
            .ok_or_else(|| changed("no feature in player answer"))?;
        let title = feature
            .pointer("/metadata/title")
            .and_then(Value::as_str)
            .filter(|title| !title.trim().is_empty())
            .ok_or_else(|| changed("no title"))?
            .to_owned();
        let representations = feature
            .get("representations")
            .and_then(Value::as_array)
            .ok_or_else(|| changed("no representations"))?;

        let mut normal = Vec::new();
        let mut vr = Vec::new();
        // Why a representation gave nothing; reported only when no clear stream is left.
        let mut skipped = None;
        for representation in representations {
            let is_vr = representation
                .get("quality")
                .and_then(Value::as_str)
                .is_some_and(|quality| quality.eq_ignore_ascii_case("VR"));
            match self.variants(representation).await {
                Ok(variants) if is_vr => vr.extend(variants.into_iter().map(as_vr)),
                Ok(variants) => normal.extend(variants),
                Err(error) if is_vr || matches!(error, ExtractError::Drm { .. }) => {
                    skipped.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        // VR is never preferred; a VR-only video still downloads.
        normal.extend(vr);
        if normal.is_empty() {
            return Err(skipped.unwrap_or_else(|| changed("no HLS stream")));
        }
        Ok(Resolved::Items(vec![MediaItem {
            source_url: url.clone(),
            file_name: file_name(Some(format!("{title}.mp4")), url, None),
            size: normal[0].size,
            variants: normal,
            selected: 0,
            package_hint: Some(title.clone()),
            headers: Vec::new(),
            title,
            restricted: false,
        }]))
    }
}

fn first_capture(regex: &LazyLock<Option<Regex>>, text: &str) -> Option<String> {
    let captures = regex.as_ref()?.captures(text)?;
    Some(captures.get(1)?.as_str().to_owned())
}

fn changed(detail: &str) -> ExtractError {
    ExtractError::Parse(format!("{CHANGED} ({detail})"))
}

/// Only the fields naming the stream kind: URLs and unrelated keys may contain "drm" harmlessly.
fn check_representation_drm(representation: &Value) -> Result<(), ExtractError> {
    let content_classes = representation
        .get("contentPackages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|package| package.get("contentClass"));
    for field in content_classes.chain(representation.get("type")) {
        check_drm(field.as_str().unwrap_or_default())?;
    }
    Ok(())
}

fn check_drm(text: &str) -> Result<(), ExtractError> {
    let Some(found) = DRM_MARKER.as_ref().and_then(|regex| regex.captures(text)) else {
        return Ok(());
    };
    let scheme = found.get(1).or_else(|| found.get(0));
    Err(ExtractError::Drm {
        scheme: scheme.map_or("drm", |m| m.as_str()).to_ascii_lowercase(),
    })
}

fn as_vr(variant: Variant) -> Variant {
    Variant {
        label: format!("VR {}", variant.label),
        ..variant
    }
}
