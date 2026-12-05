//! DASH (02 B6): MPD parsing, variants, DRM detection and the segment downloader.

mod download;
mod plan;

use std::cmp::Reverse;

use async_trait::async_trait;
use dash_mpd_core::{
    AdaptationSet, ContentProtection, MPD, Period, Representation, content_protection_type,
    is_audio_adaptation, is_video_adaptation,
};
use rd_core::plugin::{DownloadError, ExtractError, ManifestProbe};
use rd_core::{Transfer, Variant};
use rd_net::Client;
use url::Url;

use crate::segments::{extract_error, fetch_manifest, stream_error, to_extract_error};

pub use download::DashDownloader;

/// [`variants`] behind the extractor's [`ManifestProbe`] port.
pub struct DashProbe {
    client: Client,
}

impl DashProbe {
    pub fn new(client: Client) -> Self {
        Self { client }
    }
}

#[async_trait]
impl ManifestProbe for DashProbe {
    async fn variants(&self, url: &Url) -> Result<Vec<Variant>, ExtractError> {
        variants(&self.client, url).await
    }
}

/// One variant per video representation (best first, each with the best audio), or one per audio
/// representation for an audio-only MPD. DRM-protected MPDs fail with [`ExtractError::Drm`].
pub async fn variants(client: &Client, url: &Url) -> Result<Vec<Variant>, ExtractError> {
    let (_, body) = fetch_manifest(client, url, &[], None)
        .await
        .map_err(extract_error)?;
    let mpd = parse(&body).map_err(to_extract_error)?;
    let period = period(&mpd).map_err(to_extract_error)?;
    let videos = streams(period, Kind::Video);
    let audios = streams(period, Kind::Audio);
    let best_audio = audios.first();
    let seconds = (period.duration.or(mpd.mediaPresentationDuration)).map(|d| d.as_secs_f64());
    let variants: Vec<Variant> = if videos.is_empty() {
        audios
            .iter()
            .map(|audio| variant(url, None, Some(audio), seconds))
            .collect()
    } else {
        videos
            .iter()
            .map(|video| variant(url, Some(video), best_audio, seconds))
            .collect()
    };
    if variants.is_empty() {
        return Err(ExtractError::Parse(
            "MPD without video or audio representations".to_owned(),
        ));
    }
    Ok(variants)
}

/// `seconds`: the presentation's duration; with the bandwidth it gives the estimated size.
fn variant(
    url: &Url,
    video: Option<&Stream>,
    audio: Option<&Stream>,
    seconds: Option<f64>,
) -> Variant {
    let height = video.and_then(Stream::height);
    let bitrate: u64 = video.iter().chain(&audio).map(|s| s.bandwidth()).sum();
    let codecs: Vec<&str> = video
        .iter()
        .chain(&audio)
        .filter_map(|s| s.codecs())
        .collect();
    let label = match height {
        Some(height) => format!("{height}p"),
        None => format!("{} kbit/s", bitrate / 1000),
    };
    Variant {
        label,
        transfer: Transfer::Dash {
            mpd: url.clone(),
            video: video.map(|s| s.id().to_owned()),
            audio: audio.map(|s| s.id().to_owned()),
        },
        height,
        bitrate: (bitrate > 0).then_some(bitrate),
        codecs: (!codecs.is_empty()).then(|| codecs.join(",")),
        container: "mp4".to_owned(),
        size: seconds
            .filter(|_| bitrate > 0)
            .map(|seconds| (seconds * bitrate as f64 / 8.0) as u64),
        audio_only: video.is_none(),
    }
}

fn parse(body: &[u8]) -> Result<MPD, DownloadError> {
    let text = std::str::from_utf8(body).map_err(|_| stream_error("MPD is not UTF-8"))?;
    dash_mpd_core::parse(text).map_err(|error| stream_error(&format!("not a valid MPD: {error}")))
}

/// The only period of a DRM-free MPD.
fn period(mpd: &MPD) -> Result<&Period, DownloadError> {
    check_drm(mpd)?;
    match mpd.periods.as_slice() {
        [period] => Ok(period),
        [] => Err(stream_error("MPD without periods")),
        // shortcut: one period only; concatenate periods (matching representations) when needed.
        _ => Err(stream_error("multi-period MPDs not supported yet")),
    }
}

/// Any `ContentProtection` element means encrypted content (02 B6): there is no clear-key DASH case
/// worth supporting, and decryption is never attempted. Reports the named DRM system if there is one,
/// else the generic scheme (`cenc`).
fn check_drm(mpd: &MPD) -> Result<(), DownloadError> {
    let protections: Vec<&ContentProtection> = (mpd.ContentProtection.iter())
        .chain(mpd.periods.iter().flat_map(|period| {
            (period.ContentProtection.iter()).chain(period.adaptations.iter().flat_map(
                |adaptation| {
                    (adaptation.ContentProtection.iter()).chain(
                        adaptation.representations.iter().flat_map(|rep| {
                            (rep.ContentProtection.iter()).chain(
                                (rep.SubRepresentation.iter())
                                    .flat_map(|sub| sub.ContentProtection.iter()),
                            )
                        }),
                    )
                },
            ))
        }))
        .collect();
    let schemes: Vec<String> = protections
        .into_iter()
        .map(content_protection_type)
        .collect();
    let Some(first) = schemes.first() else {
        return Ok(());
    };
    let scheme = schemes
        .iter()
        .find(|scheme| *scheme != "cenc")
        .unwrap_or(first);
    Err(DownloadError::Drm {
        scheme: scheme.clone(),
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Video,
    Audio,
}

/// A representation with the adaptation set it inherits from.
struct Stream<'a> {
    adaptation: &'a AdaptationSet,
    rep: &'a Representation,
}

impl Stream<'_> {
    fn id(&self) -> &str {
        self.rep.id.as_deref().unwrap_or_default()
    }

    fn height(&self) -> Option<u32> {
        let height = self.rep.height.or(self.adaptation.height)?;
        u32::try_from(height).ok()
    }

    fn bandwidth(&self) -> u64 {
        self.rep.bandwidth.unwrap_or(0)
    }

    fn codecs(&self) -> Option<&str> {
        self.rep
            .codecs
            .as_deref()
            .or(self.adaptation.codecs.as_deref())
    }
}

/// The period's video or audio representations with an id, best first: highest resolution, then
/// bandwidth.
fn streams(period: &Period, kind: Kind) -> Vec<Stream<'_>> {
    let mut streams: Vec<Stream> = period
        .adaptations
        .iter()
        .filter(|adaptation| match kind {
            Kind::Video => is_video_adaptation(adaptation),
            Kind::Audio => is_audio_adaptation(adaptation),
        })
        .flat_map(|adaptation| {
            (adaptation.representations.iter())
                .filter(|rep| rep.id.is_some())
                .map(move |rep| Stream { adaptation, rep })
        })
        .collect();
    streams.sort_by_key(|stream| Reverse((stream.height(), stream.bandwidth())));
    streams
}

/// The chosen representations: the video (by id, else the best), then the audio (likewise). An MPD
/// without video gives only the audio.
fn select<'a>(
    period: &'a Period,
    video: Option<&str>,
    audio: Option<&str>,
) -> Result<Vec<Stream<'a>>, DownloadError> {
    let pick = |kind, id: Option<&str>| {
        let mut streams = streams(period, kind).into_iter();
        match id {
            None => Ok(streams.next()),
            Some(id) => streams
                .find(|stream| stream.id() == id)
                .map(Some)
                .ok_or_else(|| stream_error(&format!("representation {id} not found in the MPD"))),
        }
    };
    let chosen: Vec<Stream> = [pick(Kind::Video, video)?, pick(Kind::Audio, audio)?]
        .into_iter()
        .flatten()
        .collect();
    if chosen.is_empty() {
        return Err(stream_error("MPD without video or audio representations"));
    }
    Ok(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mpd(adaptations: &str) -> MPD {
        let xml = format!(
            r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT4S">
                 <Period>{adaptations}</Period></MPD>"#
        );
        dash_mpd_core::parse(&xml).unwrap()
    }

    #[test]
    fn content_protection_on_any_level_is_drm_with_the_named_system() {
        let cases = [
            (
                r#"<AdaptationSet contentType="video">
                     <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc" cenc:default_KID="10000000-1000-1000-1000-100000000001" xmlns:cenc="urn:mpeg:cenc:2013"/>
                     <ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>
                     <Representation id="v" bandwidth="1"/></AdaptationSet>"#,
                "Widevine",
            ),
            (
                r#"<AdaptationSet contentType="audio"><Representation id="a" bandwidth="1">
                     <ContentProtection schemeIdUri="urn:uuid:9A04F079-9840-4286-AB92-E65BE0885F95"/>
                   </Representation></AdaptationSet>"#,
                "PlayReady",
            ),
            (
                r#"<AdaptationSet contentType="video">
                     <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc"/>
                     <Representation id="v" bandwidth="1"/></AdaptationSet>"#,
                "cenc",
            ),
        ];
        for (adaptations, expected) in cases {
            let mpd = mpd(adaptations);
            let result = period(&mpd);
            assert!(
                matches!(&result, Err(DownloadError::Drm { scheme }) if scheme == expected),
                "{expected}: {result:?}"
            );
        }
    }

    #[test]
    fn content_protection_on_mpd_period_and_sub_representation_is_drm() {
        let widevine =
            r#"<ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>"#;
        let video = r#"<AdaptationSet contentType="video"><Representation id="v" bandwidth="1"/></AdaptationSet>"#;
        let cases = [
            format!("{widevine}<Period>{video}</Period>"),
            format!("<Period>{widevine}{video}</Period>"),
            format!(
                r#"<Period><AdaptationSet contentType="video"><Representation id="v" bandwidth="1">
                     <SubRepresentation level="0">{widevine}</SubRepresentation>
                   </Representation></AdaptationSet></Period>"#
            ),
        ];
        for body in cases {
            let xml =
                format!(r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static">{body}</MPD>"#);
            let mpd = dash_mpd_core::parse(&xml).unwrap();
            let result = period(&mpd);
            assert!(
                matches!(&result, Err(DownloadError::Drm { scheme }) if scheme == "Widevine"),
                "{body}: {result:?}"
            );
        }
    }

    #[test]
    fn size_is_estimated_from_bandwidth_and_duration() {
        let mpd = mpd(r#"
            <AdaptationSet contentType="video"><Representation id="hd" bandwidth="2000000" height="720"/></AdaptationSet>
            <AdaptationSet contentType="audio"><Representation id="hi" bandwidth="128000"/></AdaptationSet>"#);
        let period = period(&mpd).unwrap();
        let (video, audio) = (streams(period, Kind::Video), streams(period, Kind::Audio));
        let url = Url::parse("https://cdn.example/a.mpd").unwrap();

        let both = variant(&url, video.first(), audio.first(), Some(4.0));
        let sound = variant(&url, None, audio.first(), Some(4.0));
        let unknown = variant(&url, video.first(), audio.first(), None);

        // (2 000 000 + 128 000) bit/s × 4 s / 8.
        assert_eq!((both.size, both.audio_only), (Some(1_064_000), false));
        assert_eq!((sound.size, sound.audio_only), (Some(64_000), true));
        assert_eq!(unknown.size, None);
    }

    #[test]
    fn selection_takes_the_best_or_the_named_representations() {
        let mpd = mpd(r#"
            <AdaptationSet contentType="video">
              <Representation id="sd" bandwidth="500000" height="360"/>
              <Representation id="hd" bandwidth="2000000" height="720"/>
            </AdaptationSet>
            <AdaptationSet contentType="audio">
              <Representation id="lo" bandwidth="64000"/>
              <Representation id="hi" bandwidth="128000"/>
            </AdaptationSet>"#);
        let period = period(&mpd).unwrap();
        let ids = |video, audio| -> Vec<String> {
            select(period, video, audio)
                .unwrap()
                .iter()
                .map(|s| s.id().to_owned())
                .collect()
        };

        assert_eq!(ids(None, None), ["hd", "hi"]);
        assert_eq!(ids(Some("sd"), Some("lo")), ["sd", "lo"]);
        assert!(select(period, Some("4k"), None).is_err());
    }
}
