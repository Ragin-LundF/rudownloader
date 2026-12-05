use std::collections::HashSet;

use rd_core::file_name::sanitize;
use rd_core::plugin::ExtractError;
use rd_core::{MediaItem, Resolved, Transfer, Variant, VideoQuality};
use serde::Deserialize;
use url::Url;

/// The part of `yt-dlp -J --flat-playlist` output we use.
#[derive(Debug, Deserialize)]
pub(crate) struct Info {
    #[serde(rename = "_type")]
    kind: Option<String>,
    title: Option<String>,
    webpage_url: Option<String>,
    /// Unavailable playlist entries are `null`.
    #[serde(default)]
    entries: Vec<Option<Entry>>,
    #[serde(default)]
    formats: Vec<Format>,
}

#[derive(Debug, Deserialize)]
struct Entry {
    url: Option<String>,
    webpage_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Format {
    format_id: String,
    ext: String,
    vcodec: Option<String>,
    acodec: Option<String>,
    height: Option<u32>,
    /// Total bitrate in kbit/s.
    tbr: Option<f64>,
    filesize: Option<f64>,
    filesize_approx: Option<f64>,
    /// `true`, `false` or `"maybe"`.
    has_drm: Option<serde_json::Value>,
    /// Higher is better: YouTube gives the original audio language 10, the default 5.
    language_preference: Option<i32>,
}

impl Format {
    /// Unknown codecs count as present: generic sites often leave them out of single-file formats.
    fn has_video(&self) -> bool {
        self.vcodec.as_deref() != Some("none")
    }

    fn has_audio(&self) -> bool {
        self.acodec.as_deref() != Some("none")
    }

    fn bitrate(&self) -> f64 {
        self.tbr.unwrap_or(0.0)
    }

    fn has_drm(&self) -> bool {
        self.has_drm == Some(serde_json::Value::Bool(true))
    }

    fn size(&self) -> Option<u64> {
        self.filesize
            .or(self.filesize_approx)
            .map(|size| size as u64)
    }
}

/// Playlists become links to their entries (http(s) only), videos one item with their formats as variants.
pub(crate) fn resolved(
    info: Info,
    source: &Url,
    quality: VideoQuality,
) -> Result<Resolved, ExtractError> {
    if matches!(info.kind.as_deref(), Some("playlist" | "multi_video")) {
        let links = info
            .entries
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.url.or(entry.webpage_url))
            .filter_map(|link| Url::parse(&link).ok())
            .filter(|link| matches!(link.scheme(), "http" | "https"))
            .collect();
        return Ok(Resolved::Links(links));
    }
    let page = info
        .webpage_url
        .and_then(|page| Url::parse(&page).ok())
        .unwrap_or_else(|| source.clone());
    let (variants, audio_from) = variants(&info.formats, &page);
    if variants.is_empty() {
        if info.formats.iter().any(Format::has_drm) {
            return Err(ExtractError::Drm {
                scheme: "unknown".to_owned(),
            });
        }
        return Err(ExtractError::Parse("no downloadable formats".to_owned()));
    }
    let selected = preferred(&variants, audio_from, quality);
    let size = variants[selected].size;
    let title = info.title.unwrap_or_else(|| "video".to_owned());
    let stem = title.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let stem = if stem.is_empty() { "video" } else { stem };
    let file_name = sanitize(&format!("{stem}.{}", variants[selected].container));
    Ok(Resolved::Items(vec![MediaItem {
        source_url: source.clone(),
        title,
        file_name,
        size,
        variants,
        selected,
        package_hint: None,
        headers: Vec::new(),
        restricted: false,
    }]))
}

/// Video variants (one per height, best first: single-file formats and best video+audio pairs), then
/// audio-only ones (best per container, original language first if marked). DRM formats are left out.
/// Returns where the audio-only variants start.
fn variants(formats: &[Format], page: &Url) -> (Vec<Variant>, usize) {
    let formats: Vec<&Format> = formats.iter().filter(|f| !f.has_drm()).collect();
    let audio_only = || {
        formats
            .iter()
            .copied()
            .filter(|f| !f.has_video() && f.has_audio())
    };
    let language = audio_only().map(|f| f.language_preference).max().flatten();
    let audio: Vec<&Format> = best_by(
        audio_only().filter(|f| f.language_preference.is_none_or(|p| Some(p) == language)),
        |f| f.ext.clone(),
    );
    let mut video: Vec<Variant> = formats
        .iter()
        .copied()
        .filter(|f| f.has_video() && f.has_audio())
        .map(|f| single(f, page))
        .chain(
            best_by(
                formats
                    .iter()
                    .copied()
                    .filter(|f| f.has_video() && !f.has_audio()),
                |f| f.height,
            )
            .into_iter()
            .filter_map(|v| pair(v, &audio, page)),
        )
        .collect();
    video.sort_by_key(|variant| std::cmp::Reverse((variant.height, variant.bitrate)));
    video.dedup_by_key(|variant| variant.height);
    let audio_from = video.len();
    video.extend(audio.into_iter().map(|f| single(f, page)));
    (video, audio_from)
}

/// The best format per key, best first. yt-dlp's `-J` lists formats worst to best by its own sort
/// (codec, DRC, language, protocol, size), so the last one per key wins.
fn best_by<'a, K: std::hash::Hash + Eq>(
    formats: impl DoubleEndedIterator<Item = &'a Format>,
    key: impl Fn(&Format) -> K,
) -> Vec<&'a Format> {
    let mut seen = HashSet::new();
    formats.rev().filter(|f| seen.insert(key(f))).collect()
}

fn single(format: &Format, page: &Url) -> Variant {
    let label = match (format.height, format.has_video()) {
        (Some(height), true) => format!("{height}p {}", format.ext),
        (_, true) => format.ext.clone(),
        (_, false) => match format.tbr {
            Some(tbr) => format!("audio {} {tbr:.0}k", format.ext),
            None => format!("audio {}", format.ext),
        },
    };
    let codecs = [&format.vcodec, &format.acodec]
        .into_iter()
        .flatten()
        .filter(|codec| codec.as_str() != "none")
        .cloned()
        .collect::<Vec<_>>()
        .join(",");
    Variant {
        label,
        transfer: Transfer::YtDlp {
            url: page.clone(),
            format: format.format_id.clone(),
            account: None,
        },
        height: format.height.filter(|_| format.has_video()),
        bitrate: format.tbr.map(|tbr| (tbr * 1000.0) as u64),
        codecs: (!codecs.is_empty()).then_some(codecs),
        container: format.ext.clone(),
        size: format.size(),
        audio_only: !format.has_video(),
    }
}

/// Video-only `video` with the best audio of a container it merges into (`mp4`+`m4a`, `webm`+`webm`),
/// else the best audio overall, which yt-dlp merges into `mkv`.
fn pair(video: &Format, audio: &[&Format], page: &Url) -> Option<Variant> {
    let fitting = match video.ext.as_str() {
        "mp4" => "m4a",
        other => other,
    };
    let sound = audio
        .iter()
        .find(|a| a.ext == fitting)
        .or_else(|| audio.first())?;
    let container = if sound.ext == fitting {
        video.ext.clone()
    } else {
        "mkv".to_owned()
    };
    let mut variant = single(video, page);
    variant.label = format!("{}p {container}", video.height.unwrap_or_default());
    variant.transfer = Transfer::YtDlp {
        url: page.clone(),
        format: format!("{}+{}", video.format_id, sound.format_id),
        account: None,
    };
    variant.bitrate = Some(((video.bitrate() + sound.bitrate()) * 1000.0) as u64);
    variant.codecs = Some(
        [video.vcodec.as_deref(), sound.acodec.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(","),
    );
    variant.container = container;
    variant.size = variant.size.zip(sound.size()).map(|(v, a)| v + a);
    Some(variant)
}

/// Default selection from the "preferred video quality" setting (R12, UI-Q3): the best video not above
/// the limit, else the smallest video.
fn preferred(variants: &[Variant], audio_from: usize, quality: VideoQuality) -> usize {
    let limit = match quality {
        VideoQuality::Highest => return 0,
        VideoQuality::AudioOnly => {
            return if audio_from < variants.len() {
                audio_from
            } else {
                0
            };
        }
        VideoQuality::P2160 => 2160,
        VideoQuality::P1440 => 1440,
        VideoQuality::P1080 => 1080,
        VideoQuality::P720 => 720,
    };
    variants[..audio_from]
        .iter()
        .position(|variant| variant.height.is_some_and(|height| height <= limit))
        .unwrap_or(audio_from.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(json: &str, quality: VideoQuality) -> Resolved {
        let source = Url::parse("https://youtu.be/jNQXAC9IVRw").unwrap();
        resolved(serde_json::from_str(json).unwrap(), &source, quality).unwrap()
    }

    fn item(quality: VideoQuality) -> MediaItem {
        match resolve(include_str!("../tests/fixtures/video.json"), quality) {
            Resolved::Items(mut items) => items.remove(0),
            other => panic!("expected an item: {other:?}"),
        }
    }

    #[test]
    fn video_formats_become_pairs_per_height_then_audio_best_first() {
        let item = item(VideoQuality::Highest);
        let summary: Vec<(&str, String, Option<u32>, &str)> = item
            .variants
            .iter()
            .map(|v| {
                let Transfer::YtDlp { url, format, .. } = &v.transfer else {
                    panic!("not a yt-dlp transfer");
                };
                assert_eq!(url.as_str(), "https://www.youtube.com/watch?v=jNQXAC9IVRw");
                (
                    v.label.as_str(),
                    format.clone(),
                    v.height,
                    v.container.as_str(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                // Per height the video yt-dlp ranks best (`395` av01, `278` vp9); at 240p the
                // single-file `18` has the higher bitrate than `395+140`.
                ("240p mp4", "18".to_owned(), Some(240), "mp4"),
                ("144p webm", "278+251".to_owned(), Some(144), "webm"),
                // yt-dlp's order: opus over AAC, plain over DRC (`251-drc`), HLS (`233`/`234`) last.
                ("audio webm 106k", "251".to_owned(), None, "webm"),
                ("audio m4a 130k", "140".to_owned(), None, "m4a"),
                ("audio mp4", "234".to_owned(), None, "mp4"),
            ]
        );
        // Pairs add up video and audio; the UI's "Audio only" switch reads `audio_only`.
        let sizes: Vec<(Option<u64>, bool)> = item
            .variants
            .iter()
            .map(|v| (v.size, v.audio_only))
            .collect();
        assert_eq!(
            sizes,
            [
                // `18` has only `filesize_approx`; `278+251` = 185 292 + 252 182.
                (Some(635_110), false),
                (Some(437_474), false),
                (Some(252_182), true),
                (Some(309_288), true),
                (None, true),
            ]
        );
        assert_eq!(item.selected, 0);
        assert_eq!(item.title, "Me at the zoo");
        assert_eq!(item.file_name, "Me at the zoo.mp4");
        assert_eq!(
            item.variants[0].codecs.as_deref(),
            Some("avc1.42001E,mp4a.40.2")
        );
    }

    #[test]
    fn preferred_quality_picks_the_default_variant() {
        let audio = item(VideoQuality::AudioOnly);
        assert_eq!(audio.selected, 2);
        assert_eq!(audio.file_name, "Me at the zoo.webm");
        assert_eq!(audio.size, Some(252_182));
        // Nothing above 240p here: the best video stays the default.
        assert_eq!(item(VideoQuality::P720).selected, 0);
    }

    #[test]
    fn quality_limit_skips_taller_videos_and_falls_back_to_the_smallest() {
        let variant = |height| Variant {
            label: String::new(),
            transfer: Transfer::YtDlp {
                url: Url::parse("https://example.com/").unwrap(),
                format: String::new(),
                account: None,
            },
            height: Some(height),
            bitrate: None,
            codecs: None,
            container: "mp4".to_owned(),
            size: None,
            audio_only: false,
        };
        let variants = [variant(2160), variant(1080), variant(720)];
        assert_eq!(preferred(&variants, 3, VideoQuality::P1440), 1);
        assert_eq!(preferred(&variants, 3, VideoQuality::P1080), 1);
        assert_eq!(preferred(&variants[..1], 1, VideoQuality::P720), 0);
        assert_eq!(preferred(&variants, 3, VideoQuality::AudioOnly), 0);
    }

    #[test]
    fn playlist_becomes_links_to_its_entries() {
        let Resolved::Links(links) = resolve(
            include_str!("../tests/fixtures/playlist.json"),
            VideoQuality::Highest,
        ) else {
            panic!("expected links");
        };
        assert_eq!(links.len(), 7);
        assert_eq!(
            links[0].as_str(),
            "https://www.youtube.com/watch?v=MMxFDaIOHsE"
        );
    }

    fn formats_of(json: serde_json::Value) -> Resolved {
        let source = Url::parse("https://example.com/v").unwrap();
        let info = serde_json::json!({ "title": "x", "formats": json });
        resolved(
            serde_json::from_value(info).unwrap(),
            &source,
            VideoQuality::Highest,
        )
        .unwrap()
    }

    fn formats(found: Resolved) -> Vec<String> {
        let Resolved::Items(items) = found else {
            panic!("expected an item");
        };
        items[0]
            .variants
            .iter()
            .map(|v| match &v.transfer {
                Transfer::YtDlp { format, .. } => format.clone(),
                other => panic!("not a yt-dlp transfer: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn drm_formats_are_skipped_and_the_original_audio_language_wins() {
        let audio = |id: &str, language_preference: i32| {
            serde_json::json!({
                "format_id": id, "ext": "m4a", "vcodec": "none", "acodec": "mp4a",
                "language_preference": language_preference,
            })
        };
        let mixed = formats_of(serde_json::json!([
            audio("140-orig", 10),
            audio("140-dub", -1),
            { "format_id": "1080", "ext": "mp4", "vcodec": "avc1", "acodec": "none",
              "height": 1080, "has_drm": true },
            { "format_id": "720", "ext": "mp4", "vcodec": "avc1", "acodec": "none",
              "height": 720, "has_drm": "maybe" },
        ]));
        assert_eq!(formats(mixed), ["720+140-orig", "140-orig"]);

        let source = Url::parse("https://example.com/v").unwrap();
        let only_drm = serde_json::json!({ "formats": [
            { "format_id": "1", "ext": "mp4", "has_drm": true },
        ]});
        let result = resolved(
            serde_json::from_value(only_drm).unwrap(),
            &source,
            VideoQuality::Highest,
        );
        assert!(matches!(result, Err(ExtractError::Drm { .. })));
    }

    #[test]
    fn long_titles_leave_room_for_the_work_folder_suffix() {
        let title = "\u{1F600}".repeat(130);
        let Resolved::Items(items) = resolve(
            &serde_json::json!({ "title": title, "formats": [{ "format_id": "18", "ext": "mp4" }] })
                .to_string(),
            VideoQuality::Highest,
        ) else {
            panic!("expected an item");
        };
        // The downloader's work folder is `<file name>.ytdlp`, its part file `<file name>.part`.
        let work = format!("{}.ytdlp", items[0].file_name);
        assert!(work.len() <= 255, "{work}");
        assert!(items[0].file_name.ends_with("\u{1F600}.mp4"));
    }
}
