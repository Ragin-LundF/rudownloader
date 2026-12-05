use std::time::Duration;

use dash_mpd_core::{Initialization, MPD, Period, SegmentList, SegmentTemplate, SegmentTimeline};
use rd_core::plugin::DownloadError;
use url::Url;

use super::Stream;
use crate::segments::{Resource, Segment, join, stream_error};

/// More segments than a multi-day stream has: protects against manifests that would exhaust memory.
const MAX_SEGMENTS: u64 = 200_000;
/// Widest `%0<width>d` format tag accepted in a template.
const MAX_FORMAT_WIDTH: usize = 32;

/// How a representation's media is addressed.
#[derive(Debug, PartialEq)]
pub(super) enum Track {
    Segments(Vec<Segment>),
    /// One file (SegmentBase or a bare BaseURL); the downloader splits it into byte ranges.
    File(Url),
}

/// Resolves the segments of `stream` in the MPD fetched from `mpd_url`. The most specific
/// SegmentTemplate or SegmentList wins (representation, adaptation set, period).
pub(super) fn track(
    mpd: &MPD,
    mpd_url: &Url,
    period: &Period,
    stream: &Stream,
) -> Result<Track, DownloadError> {
    let (adaptation, rep) = (stream.adaptation, stream.rep);
    let template = (rep.SegmentTemplate.as_ref())
        .or(adaptation.SegmentTemplate.as_ref())
        .or(period.SegmentTemplate.as_ref());
    let list = (rep.SegmentList.as_ref())
        .or(adaptation.SegmentList.as_ref())
        .or(period.SegmentList.as_ref());
    let mut base = mpd_url.clone();
    let base_urls = [
        mpd.base_url.first(),
        period.BaseURL.first(),
        adaptation.BaseURL.first(),
        rep.BaseURL.first(),
    ];
    if base_urls.iter().all(Option::is_none) && template.is_none() && list.is_none() {
        return Err(stream_error("representation without BaseURL or segments"));
    }
    for base_url in base_urls.into_iter().flatten() {
        base = join(&base, &base_url.base)?;
    }
    let total = period.duration.or(mpd.mediaPresentationDuration);
    let segments = match (template, list) {
        (Some(template), _) => from_template(template, &base, stream, total)?,
        (None, Some(list)) => from_list(list, &base)?,
        (None, None) => return Ok(Track::File(base)),
    };
    if segments.is_empty() {
        return Err(stream_error("representation without segments"));
    }
    Ok(Track::Segments(segments))
}

fn from_template(
    template: &SegmentTemplate,
    base: &Url,
    stream: &Stream,
    total: Option<Duration>,
) -> Result<Vec<Segment>, DownloadError> {
    let (id, bandwidth) = (stream.id(), stream.bandwidth());
    let media =
        (template.media.as_deref()).ok_or_else(|| stream_error("SegmentTemplate without media"))?;
    let start = template.startNumber.unwrap_or(1);
    let timescale = template.timescale.unwrap_or(1).max(1);
    let offset = template.presentationTimeOffset.unwrap_or(0);
    let total_ticks = total.map(|total| total.as_secs_f64() * timescale as f64);
    let numbered = match &template.SegmentTimeline {
        Some(timeline) => timeline_segments(timeline, start, offset, total_ticks)?,
        None => fixed_segments(template, start, offset, total_ticks)?,
    };
    let init = match (&template.initialization, &template.Initialization) {
        (Some(initialization), _) => Some(Resource {
            url: join(base, &fill(initialization, id, bandwidth, 0, 0)?)?,
            range: None,
            total: None,
        }),
        (None, Some(initialization)) => Some(init_resource(initialization, base)?),
        (None, None) => None,
    };
    let mut segments = Vec::with_capacity(numbered.len());
    for (number, time) in numbered {
        segments.push(Segment {
            resource: Resource {
                url: join(base, &fill(media, id, bandwidth, number, time)?)?,
                range: None,
                total: None,
            },
            key: None,
            init: None,
        });
    }
    if let Some(first) = segments.first_mut() {
        first.init = init;
    }
    Ok(segments)
}

/// `($Number$, $Time$)` of each segment of a SegmentTimeline. `r="-1"` repeats up to the next `t`
/// or the end of the period, which is `offset` (the presentationTimeOffset) plus its duration on the
/// media timeline the `t` values use.
fn timeline_segments(
    timeline: &SegmentTimeline,
    start: u64,
    offset: u64,
    total_ticks: Option<f64>,
) -> Result<Vec<(u64, u64)>, DownloadError> {
    let mut numbered = Vec::new();
    let mut time = 0u64;
    for (i, s) in timeline.segments.iter().enumerate() {
        if s.d == 0 {
            return Err(stream_error("SegmentTimeline entry without duration"));
        }
        time = s.t.unwrap_or(time);
        let count = match s.r {
            Some(repeat) if repeat < 0 => {
                let end = match timeline.segments.get(i + 1).and_then(|next| next.t) {
                    Some(next) => next as f64,
                    None => {
                        offset as f64
                            + total_ticks.ok_or_else(|| {
                                stream_error("open SegmentTimeline repeat without duration")
                            })?
                    }
                };
                segment_count((end - time as f64) / s.d as f64)?
            }
            repeat => repeat.unwrap_or(0).unsigned_abs().saturating_add(1),
        };
        if (numbered.len() as u64).saturating_add(count) > MAX_SEGMENTS {
            return Err(stream_error("too many segments"));
        }
        for _ in 0..count {
            numbered.push((segment_number(start, numbered.len() as u64)?, time));
            time = time.saturating_add(s.d);
        }
    }
    Ok(numbered)
}

/// `($Number$, $Time$)` of each segment of a template with a fixed segment `duration`. `$Time$` is
/// on the media timeline like a SegmentTimeline's `t`: `offset` (the presentationTimeOffset) plus the
/// segment's start in the period.
fn fixed_segments(
    template: &SegmentTemplate,
    start: u64,
    offset: u64,
    total_ticks: Option<f64>,
) -> Result<Vec<(u64, u64)>, DownloadError> {
    let duration = (template.duration)
        .filter(|duration| *duration > 0.0)
        .ok_or_else(|| stream_error("SegmentTemplate without duration or SegmentTimeline"))?;
    let count = match (template.endNumber, total_ticks) {
        (Some(end), _) => end.saturating_add(1).saturating_sub(start),
        (None, Some(ticks)) => segment_count(ticks / duration)?,
        (None, None) => return Err(stream_error("MPD without duration")),
    };
    if count > MAX_SEGMENTS {
        return Err(stream_error("too many segments"));
    }
    (0..count)
        .map(|i| {
            let time = offset.saturating_add((i as f64 * duration).round() as u64);
            Ok((segment_number(start, i)?, time))
        })
        .collect()
}

/// `raw` segments rounded up, refused above the cap before the cast (which would saturate).
fn segment_count(raw: f64) -> Result<u64, DownloadError> {
    let count = raw.ceil().max(0.0);
    if count > MAX_SEGMENTS as f64 {
        return Err(stream_error("too many segments"));
    }
    Ok(count as u64)
}

fn segment_number(start: u64, index: u64) -> Result<u64, DownloadError> {
    start
        .checked_add(index)
        .ok_or_else(|| stream_error("segment number out of range"))
}

fn from_list(list: &SegmentList, base: &Url) -> Result<Vec<Segment>, DownloadError> {
    let mut segments = Vec::with_capacity(list.segment_urls.len());
    for segment_url in &list.segment_urls {
        let url = match &segment_url.media {
            Some(media) => join(base, media)?,
            None => base.clone(),
        };
        let range = segment_url.mediaRange.as_deref().map(range).transpose()?;
        segments.push(Segment {
            resource: Resource {
                url,
                range,
                total: None,
            },
            key: None,
            init: None,
        });
    }
    if let (Some(first), Some(initialization)) = (segments.first_mut(), &list.Initialization) {
        first.init = Some(init_resource(initialization, base)?);
    }
    Ok(segments)
}

fn init_resource(initialization: &Initialization, base: &Url) -> Result<Resource, DownloadError> {
    Ok(Resource {
        url: match &initialization.sourceURL {
            Some(source) => join(base, source)?,
            None => base.clone(),
        },
        range: initialization.range.as_deref().map(range).transpose()?,
        total: None,
    })
}

/// `first-last`, inclusive.
fn range(text: &str) -> Result<(u64, u64), DownloadError> {
    text.split_once('-')
        .and_then(|(first, last)| Some((first.trim().parse().ok()?, last.trim().parse().ok()?)))
        .filter(|(first, last)| first <= last)
        .ok_or_else(|| stream_error(&format!("invalid byte range {text}")))
}

/// Replaces the template identifiers (`$RepresentationID$`, `$Number$`, `$Time$`, `$Bandwidth$`,
/// optionally with a `%0<width>d` format tag, and `$$`).
fn fill(
    template: &str,
    id: &str,
    bandwidth: u64,
    number: u64,
    time: u64,
) -> Result<String, DownloadError> {
    let invalid = || stream_error(&format!("invalid template {template}"));
    let parts: Vec<&str> = template.split('$').collect();
    if parts.len().is_multiple_of(2) {
        return Err(invalid());
    }
    let mut filled = String::new();
    for (i, part) in parts.into_iter().enumerate() {
        if i % 2 == 0 {
            filled.push_str(part);
            continue;
        }
        let (name, format) = match part.split_once('%') {
            Some((name, format)) => (name, Some(format)),
            None => (part, None),
        };
        let value = match name {
            "" => "$".to_owned(),
            "RepresentationID" => id.to_owned(),
            "Number" => number.to_string(),
            "Time" => time.to_string(),
            "Bandwidth" => bandwidth.to_string(),
            _ => return Err(invalid()),
        };
        let width = match format {
            None => 0,
            Some(format) => format
                .strip_suffix('d')
                .and_then(|width| width.parse::<usize>().ok())
                .filter(|width| *width <= MAX_FORMAT_WIDTH)
                .ok_or_else(invalid)?,
        };
        filled.push_str(&format!("{value:0>width$}"));
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::super::{period, select};
    use super::*;

    /// URL, byte range and whether an init section comes first, per segment.
    type Summary = Vec<(String, Option<(u64, u64)>, bool)>;

    fn segments(adaptations: &str) -> Result<Summary, DownloadError> {
        segments_of(&format!(
            "<BaseURL>media/</BaseURL><Period>{adaptations}</Period>"
        ))
    }

    fn segments_of(body: &str) -> Result<Summary, DownloadError> {
        let xml = format!(
            r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT5S">
                 {body}</MPD>"#
        );
        let mpd = dash_mpd_core::parse(&xml).unwrap();
        let period = period(&mpd)?;
        let stream = select(period, None, None)?.remove(0);
        let url = Url::parse("https://cdn.example/v/manifest.mpd").unwrap();
        match track(&mpd, &url, period, &stream)? {
            Track::Segments(segments) => Ok(segments
                .into_iter()
                .map(|s| {
                    (
                        s.resource.url.to_string(),
                        s.resource.range,
                        s.init.is_some(),
                    )
                })
                .collect()),
            Track::File(url) => Ok(vec![(url.to_string(), None, false)]),
        }
    }

    #[test]
    fn timeline_numbers_times_and_open_repeats() {
        let segments = segments(
            r#"<AdaptationSet contentType="video"><Representation id="v1" bandwidth="9">
                 <SegmentTemplate timescale="10" startNumber="3" initialization="i-$RepresentationID$.mp4"
                                  media="$RepresentationID$/$Number%03d$-$Time$.m4s">
                   <SegmentTimeline><S t="5" d="10" r="1"/><S d="5" r="-1"/></SegmentTimeline>
                 </SegmentTemplate></Representation></AdaptationSet>"#,
        )
        .unwrap();
        let names: Vec<&str> = segments
            .iter()
            .map(|(url, _, _)| url.trim_start_matches("https://cdn.example/v/media/"))
            .collect();
        // 5 s at timescale 10 = 50 ticks: 5..15, 15..25, then 5-tick segments up to 50.
        assert_eq!(
            names,
            [
                "v1/003-5.m4s",
                "v1/004-15.m4s",
                "v1/005-25.m4s",
                "v1/006-30.m4s",
                "v1/007-35.m4s",
                "v1/008-40.m4s",
                "v1/009-45.m4s"
            ]
        );
        assert!(segments[0].2, "init section on the first segment");
        assert!(segments[1..].iter().all(|(_, _, init)| !init));
    }

    #[test]
    fn open_repeat_ends_at_the_presentation_time_offset_plus_the_duration() {
        let segments = segments(
            r#"<AdaptationSet contentType="video"><Representation id="v" bandwidth="9">
                 <SegmentTemplate timescale="1000" presentationTimeOffset="1000000" media="$Time$.m4s">
                   <SegmentTimeline><S t="1000000" d="1000"/><S d="1000" r="-1"/></SegmentTimeline>
                 </SegmentTemplate></Representation></AdaptationSet>"#,
        )
        .unwrap();
        assert_eq!(segments.len(), 5);
        assert!(segments[4].0.ends_with("/1004000.m4s"), "{segments:?}");
    }

    #[test]
    fn fixed_duration_time_starts_at_the_presentation_time_offset() {
        let segments = segments(
            r#"<AdaptationSet contentType="audio">
                 <SegmentTemplate timescale="1000" duration="2000" presentationTimeOffset="500" media="a-$Time$.m4s"/>
                 <Representation id="a" bandwidth="9"/></AdaptationSet>"#,
        )
        .unwrap();
        let names: Vec<&str> = segments.iter().map(|(url, _, _)| url.as_str()).collect();
        assert_eq!(
            names,
            [
                "https://cdn.example/v/media/a-500.m4s",
                "https://cdn.example/v/media/a-2500.m4s",
                "https://cdn.example/v/media/a-4500.m4s"
            ]
        );
    }

    #[test]
    fn fixed_duration_template_covers_the_presentation() {
        let segments = segments(
            r#"<AdaptationSet contentType="audio">
                 <SegmentTemplate timescale="1000" duration="2000" media="a-$Number$.m4s"/>
                 <Representation id="a" bandwidth="9"/></AdaptationSet>"#,
        )
        .unwrap();
        let names: Vec<&str> = segments.iter().map(|(url, _, _)| url.as_str()).collect();
        assert_eq!(
            names,
            [
                "https://cdn.example/v/media/a-1.m4s",
                "https://cdn.example/v/media/a-2.m4s",
                "https://cdn.example/v/media/a-3.m4s"
            ]
        );
    }

    #[test]
    fn segment_list_ranges_and_single_files() {
        let list = segments(
            r#"<AdaptationSet contentType="video"><Representation id="v" bandwidth="9">
                 <BaseURL>all.mp4</BaseURL>
                 <SegmentList><Initialization range="0-99"/>
                   <SegmentURL mediaRange="100-199"/><SegmentURL media="b.m4s"/></SegmentList>
               </Representation></AdaptationSet>"#,
        )
        .unwrap();
        assert_eq!(
            list,
            [
                (
                    "https://cdn.example/v/media/all.mp4".to_owned(),
                    Some((100, 199)),
                    true
                ),
                ("https://cdn.example/v/media/b.m4s".to_owned(), None, false)
            ]
        );

        let single = segments(
            r#"<AdaptationSet contentType="video"><Representation id="v" bandwidth="9">
                 <BaseURL>https://other.example/one.mp4</BaseURL><SegmentBase indexRange="10-20"/>
               </Representation></AdaptationSet>"#,
        )
        .unwrap();
        assert_eq!(
            single,
            [("https://other.example/one.mp4".to_owned(), None, false)]
        );

        // Without any BaseURL the single file would be the MPD itself.
        let no_base = segments_of(
            r#"<Period><AdaptationSet contentType="video"><Representation id="v" bandwidth="9">
                 <SegmentBase/></Representation></AdaptationSet></Period>"#,
        );
        assert!(
            matches!(&no_base, Err(DownloadError::Stream(m)) if m.contains("without BaseURL")),
            "{no_base:?}"
        );
    }

    #[test]
    fn hostile_templates_and_timelines_are_refused() {
        for (adaptation, expected) in [
            (
                r#"media="$Number%999999d$.m4s" duration="1""#,
                "invalid template",
            ),
            (r#"media="$Unknown$.m4s" duration="1""#, "invalid template"),
            (r#"media="$Number.m4s" duration="1""#, "invalid template"),
            (
                r#"media="$Number$.m4s" duration="0.000001""#,
                "too many segments",
            ),
            (
                r#"media="$Number$.m4s" duration="1" endNumber="18446744073709551615""#,
                "too many segments",
            ),
            (
                r#"media="$Number$.m4s" duration="1" startNumber="18446744073709551614""#,
                "segment number out of range",
            ),
        ] {
            let result = segments(&format!(
                r#"<AdaptationSet contentType="video"><SegmentTemplate {adaptation}/>
                     <Representation id="v" bandwidth="9"/></AdaptationSet>"#
            ));
            assert!(
                matches!(&result, Err(DownloadError::Stream(m)) if m.contains(expected)),
                "{adaptation}: {result:?}"
            );
        }
        let huge_repeat = segments(
            r#"<AdaptationSet contentType="video"><SegmentTemplate media="$Number$.m4s">
                 <SegmentTimeline><S d="1" r="999999999"/></SegmentTimeline></SegmentTemplate>
                 <Representation id="v" bandwidth="9"/></AdaptationSet>"#,
        );
        assert!(matches!(huge_repeat, Err(DownloadError::Stream(m)) if m.contains("too many")));
        let huge_timescale = segments(
            r#"<AdaptationSet contentType="video">
                 <SegmentTemplate timescale="18446744073709551615" media="$Number$.m4s">
                   <SegmentTimeline><S d="1"/><S d="1" r="-1"/></SegmentTimeline></SegmentTemplate>
                 <Representation id="v" bandwidth="9"/></AdaptationSet>"#,
        );
        assert!(
            matches!(&huge_timescale, Err(DownloadError::Stream(m)) if m.contains("too many")),
            "{huge_timescale:?}"
        );
    }
}
