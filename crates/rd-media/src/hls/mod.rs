//! HLS (02 B6): playlists, variants, DRM detection and the segment downloader.

mod download;
mod plan;

use std::cmp::Reverse;

use async_trait::async_trait;
use m3u8_rs::{
    AlternativeMedia, AlternativeMediaType, ExtTag, Key, KeyMethod, MasterPlaylist, MediaPlaylist,
    MediaSegment, Playlist, VariantStream,
};
use rd_core::plugin::{DownloadError, ExtractError, ManifestProbe};
use rd_core::{Transfer, Variant};
use rd_net::Client;
use rd_net::transfer::Failure;
use url::Url;

use crate::segments::{extract_error, fetch_manifest, stream_error, to_extract_error};

pub use download::HlsDownloader;

/// [`variants`] behind the extractor's [`ManifestProbe`] port.
pub struct HlsProbe {
    client: Client,
}

impl HlsProbe {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
}

#[async_trait]
impl ManifestProbe for HlsProbe {
    async fn variants(&self, url: &Url) -> Result<Vec<Variant>, ExtractError> {
        variants(&self.client, url).await
    }
}

/// One variant per stream of a master playlist (best first), or one for a media playlist.
/// DRM-protected streams fail with [`ExtractError::Drm`]: the session keys of the master and the keys
/// of every media playlist (variants and audio renditions) are checked.
pub async fn variants(client: &Client, url: &Url) -> Result<Vec<Variant>, ExtractError> {
    let (base, playlist) = fetch_playlist(client, url).await.map_err(extract_error)?;
    let master = match playlist {
        Playlist::MediaPlaylist(media) => {
            check_media_keys(&media).map_err(to_extract_error)?;
            return Ok(vec![variant(url, None, None)]);
        }
        Playlist::MasterPlaylist(master) => master,
    };
    check_session_keys(&master).map_err(to_extract_error)?;
    let streams = best_first(&master.variants);
    if streams.is_empty() {
        return Err(ExtractError::Parse(
            "master playlist without variants".to_owned(),
        ));
    }
    // Keys usually appear only in the media playlists.
    let mut media_urls = Vec::new();
    let uris = (streams.iter().map(|stream| stream.uri.as_str()))
        .chain(audio_renditions(&master).filter_map(|media| media.uri.as_deref()));
    for uri in uris {
        let media_url = base
            .join(uri)
            .map_err(|error| ExtractError::Parse(error.to_string()))?;
        if !media_urls.contains(&media_url) {
            media_urls.push(media_url);
        }
    }
    let durations =
        futures_util::future::try_join_all(media_urls.iter().map(|media_url| async move {
            match fetch_playlist(client, media_url).await {
                Ok((_, Playlist::MediaPlaylist(media))) => {
                    check_media_keys(&media).map_err(to_extract_error)?;
                    Ok(vod_seconds(&media))
                }
                Ok((_, Playlist::MasterPlaylist(_))) => Ok(None),
                Err(failure) => Err(extract_error(failure)),
            }
        }))
        .await?;
    Ok(streams
        .into_iter()
        .map(|stream| {
            let seconds = base
                .join(&stream.uri)
                .ok()
                .and_then(|media_url| media_urls.iter().position(|known| *known == media_url))
                .and_then(|index| durations[index]);
            variant(url, Some(stream), seconds)
        })
        .collect())
}

/// The length of a finished (VOD) playlist; `None` for a live one, whose end is unknown.
fn vod_seconds(media: &MediaPlaylist) -> Option<f64> {
    media.end_list.then(|| {
        media
            .segments
            .iter()
            .map(|segment| f64::from(segment.duration))
            .sum()
    })
}

fn audio_renditions(master: &MasterPlaylist) -> impl Iterator<Item = &AlternativeMedia> {
    master
        .alternatives
        .iter()
        .filter(|media| media.media_type == AlternativeMediaType::Audio)
}

/// The separate audio playlist of `stream` (02 B6): the default rendition of its audio group, else the
/// first one. `None` when the stream has no group or the group's audio is muxed into the stream.
fn audio_rendition<'a>(
    master: &'a MasterPlaylist,
    stream: &VariantStream,
) -> Option<&'a AlternativeMedia> {
    let group = stream.audio.as_deref()?;
    let mut in_group = audio_renditions(master)
        .filter(|media| media.group_id == group && media.uri.is_some())
        .peekable();
    let first = *in_group.peek()?;
    Some(in_group.find(|media| media.default).unwrap_or(first))
}

/// Playable streams (no I-frame-only ones), highest resolution and then bandwidth first.
fn best_first(streams: &[VariantStream]) -> Vec<&VariantStream> {
    let mut playable: Vec<&VariantStream> =
        streams.iter().filter(|stream| !stream.is_i_frame).collect();
    playable.sort_by_key(|stream| {
        Reverse((
            stream.resolution.map(|resolution| resolution.height),
            stream.bandwidth,
        ))
    });
    playable
}

/// `stream` is `None` for a media playlist; the variant id is the stream's URI in the master.
/// `seconds` (VOD length of the stream's playlist) with the bandwidth gives the estimated size.
fn variant(url: &Url, stream: Option<&VariantStream>, seconds: Option<f64>) -> Variant {
    let height = stream
        .and_then(|stream| stream.resolution)
        .and_then(|resolution| u32::try_from(resolution.height).ok());
    let label = match (height, stream) {
        (Some(height), _) => format!("{height}p"),
        (None, Some(stream)) => format!("{} kbit/s", stream.bandwidth / 1000),
        (None, None) => "mp4".to_owned(),
    };
    Variant {
        label,
        transfer: Transfer::Hls {
            master_or_media: url.clone(),
            variant_id: stream.map(|stream| stream.uri.clone()).unwrap_or_default(),
        },
        height,
        bitrate: stream.map(|stream| stream.bandwidth),
        codecs: stream.and_then(|stream| stream.codecs.clone()),
        container: "mp4".to_owned(),
        size: stream.zip(seconds).map(|(stream, seconds)| {
            let bandwidth = stream.average_bandwidth.unwrap_or(stream.bandwidth);
            (seconds * bandwidth as f64 / 8.0) as u64
        }),
        audio_only: false,
    }
}

/// The DRM system behind a key, or `None` for no encryption and AES-128 with a clear key (Q13).
fn drm_scheme(key: &Key) -> Option<String> {
    let format = key
        .keyformat
        .as_deref()
        .unwrap_or("identity")
        .to_ascii_lowercase();
    let sample_aes = match &key.method {
        KeyMethod::None => return None,
        KeyMethod::AES128 => false,
        KeyMethod::SampleAES => true,
        KeyMethod::Other(method) => method.starts_with("SAMPLE-AES"),
    };
    if format == "identity" && !sample_aes {
        return None;
    }
    let scheme = if format.contains("widevine") || format.contains("edef8ba9") {
        "Widevine"
    } else if format.contains("playready") || format.contains("9a04f079") {
        "PlayReady"
    } else if format.contains("com.apple.streamingkeydelivery") {
        "FairPlay"
    } else if sample_aes {
        "SAMPLE-AES"
    } else {
        return Some(format);
    };
    Some(scheme.to_owned())
}

fn check_session_keys(master: &MasterPlaylist) -> Result<(), DownloadError> {
    if let Some(scheme) = master.session_key.iter().find_map(|key| drm_scheme(&key.0)) {
        return Err(DownloadError::Drm { scheme });
    }
    if master
        .unknown_tags
        .iter()
        .any(|tag| tag.tag == "X-SESSION-KEY")
    {
        return Err(stream_error("unreadable session key"));
    }
    Ok(())
}

fn check_media_keys(media: &MediaPlaylist) -> Result<(), DownloadError> {
    for segment in &media.segments {
        clears_key(segment)?;
        if let Some(scheme) = segment.key.as_ref().and_then(drm_scheme) {
            return Err(DownloadError::Drm { scheme });
        }
    }
    Ok(())
}

/// Whether the segment carries a key tag that m3u8-rs could not parse and that ends encryption.
/// m3u8-rs 6.0.1 rejects `METHOD=NONE` without IV (inverted check) and keeps it as an unknown tag;
/// any other unparsed key tag may hide DRM and fails closed.
fn clears_key(segment: &MediaSegment) -> Result<bool, DownloadError> {
    let mut clears = false;
    for tag in segment.unknown_tags.iter().filter(|tag| tag.tag == "X-KEY") {
        if method(tag) != Some("NONE") {
            return Err(stream_error("unreadable EXT-X-KEY tag"));
        }
        clears = true;
    }
    Ok(clears)
}

/// The `METHOD` attribute of a key tag. Attributes are split at commas outside quoted strings.
fn method(tag: &ExtTag) -> Option<&str> {
    let rest = tag.rest.as_deref()?;
    let mut quoted = false;
    rest.split(|c| {
        if c == '"' {
            quoted = !quoted;
        }
        c == ',' && !quoted
    })
    .find_map(|attribute| attribute.trim().strip_prefix("METHOD="))
}

/// Fetches and parses a playlist once; returns it with its final URL, the base for relative URIs.
async fn fetch_playlist(client: &Client, url: &Url) -> Result<(Url, Playlist), Failure> {
    let (base, body) = fetch_manifest(client, url, &[], None).await?;
    Ok((base, parse_playlist(&body).map_err(Failure::Fatal)?))
}

fn parse_playlist(body: &[u8]) -> Result<Playlist, DownloadError> {
    m3u8_rs::parse_playlist_res(body).map_err(|_| stream_error("not a valid HLS playlist"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(method: &str, keyformat: Option<&str>) -> Key {
        Key {
            method: method.parse().unwrap(),
            uri: Some("https://example.com/key".to_owned()),
            iv: None,
            keyformat: keyformat.map(str::to_owned),
            keyformatversions: None,
        }
    }

    #[test]
    fn only_clear_keys_pass_the_drm_check() {
        let cases = [
            ("NONE", Some("com.widevine.alpha"), None),
            ("AES-128", None, None),
            ("AES-128", Some("identity"), None),
            ("SAMPLE-AES", None, Some("SAMPLE-AES")),
            ("SAMPLE-AES-CTR", Some("identity"), Some("SAMPLE-AES")),
            (
                "SAMPLE-AES-CTR",
                Some("urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"),
                Some("Widevine"),
            ),
            (
                "SAMPLE-AES",
                Some("com.microsoft.playready"),
                Some("PlayReady"),
            ),
            (
                "SAMPLE-AES",
                Some("com.apple.streamingkeydelivery"),
                Some("FairPlay"),
            ),
            ("AES-128", Some("com.example.drm"), Some("com.example.drm")),
        ];
        for (method, keyformat, expected) in cases {
            assert_eq!(
                drm_scheme(&key(method, keyformat)).as_deref(),
                expected,
                "{method} {keyformat:?}"
            );
        }
    }
}
