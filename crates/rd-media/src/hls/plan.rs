use m3u8_rs::{ByteRange, Key, KeyMethod, MediaPlaylist};
use rd_core::plugin::DownloadError;
use url::Url;

use super::{clears_key, drm_scheme};
use crate::segments::{AesKey, Resource, Segment, join, stream_error};

/// Resolves the segments of a finished (VOD) media playlist against its URL `base`.
pub(super) fn segments(base: &Url, media: &MediaPlaylist) -> Result<Vec<Segment>, DownloadError> {
    if !media.end_list {
        return Err(stream_error("live streams not supported yet"));
    }
    let mut key: Option<&Key> = None;
    let mut map: Option<Resource> = None;
    let mut previous: Option<Resource> = None;
    let mut planned = Vec::with_capacity(media.segments.len());
    for (index, segment) in media.segments.iter().enumerate() {
        // shortcut: one continuous stream only; join per discontinuity (ffmpeg concat) when needed.
        if index > 0 && segment.discontinuity {
            return Err(stream_error("discontinuities not supported yet"));
        }
        if clears_key(segment)? {
            key = None;
        }
        key = segment.key.as_ref().or(key);
        let url = join(base, &segment.uri)?;
        let range = segment
            .byte_range
            .as_ref()
            .map(|range| byte_range(range, previous.as_ref().filter(|p| p.url == url)));
        let resource = Resource {
            url,
            range,
            total: None,
        };
        let init = match &segment.map {
            Some(new_map) => {
                let new_map = Resource {
                    url: join(base, &new_map.uri)?,
                    range: new_map.byte_range.as_ref().map(|r| byte_range(r, None)),
                    total: None,
                };
                match &map {
                    None => {
                        map = Some(new_map.clone());
                        Some(new_map)
                    }
                    Some(current) if *current == new_map => None,
                    Some(_) => return Err(stream_error("discontinuities not supported yet")),
                }
            }
            None => None,
        };
        let sequence = media.media_sequence + index as u64;
        planned.push(Segment {
            resource: resource.clone(),
            key: key
                .map(|key| aes_key(base, key, sequence))
                .transpose()?
                .flatten(),
            init,
        });
        previous = Some(resource);
    }
    Ok(planned)
}

/// A missing offset continues right after the previous sub-range of the same resource.
fn byte_range(range: &ByteRange, previous: Option<&Resource>) -> (u64, u64) {
    let first = range.offset.unwrap_or_else(|| {
        previous
            .and_then(|previous| previous.range)
            .map_or(0, |(_, last)| last + 1)
    });
    (first, first + range.length.saturating_sub(1))
}

fn aes_key(base: &Url, key: &Key, sequence: u64) -> Result<Option<AesKey>, DownloadError> {
    if let Some(scheme) = drm_scheme(key) {
        return Err(DownloadError::Drm { scheme });
    }
    match &key.method {
        KeyMethod::None => Ok(None),
        KeyMethod::AES128 => {
            let uri = key
                .uri
                .as_deref()
                .ok_or_else(|| stream_error("AES-128 key without URI"))?;
            let iv = match &key.iv {
                Some(iv) => parse_iv(iv).ok_or_else(|| stream_error("invalid AES-128 IV"))?,
                None => (u128::from(sequence)).to_be_bytes(),
            };
            Ok(Some(AesKey {
                uri: join(base, uri)?,
                iv,
            }))
        }
        other => Err(stream_error(&format!("unsupported encryption {other}"))),
    }
}

/// `0x` followed by 32 hex digits.
fn parse_iv(iv: &str) -> Option<[u8; 16]> {
    let hex = iv.strip_prefix("0x").or_else(|| iv.strip_prefix("0X"))?;
    if hex.len() != 32 {
        return None;
    }
    u128::from_str_radix(hex, 16).ok().map(u128::to_be_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(text: &str) -> Result<Vec<Segment>, DownloadError> {
        let media = m3u8_rs::parse_media_playlist_res(text.as_bytes()).unwrap();
        segments(
            &Url::parse("https://cdn.example/v/index.m3u8").unwrap(),
            &media,
        )
    }

    #[test]
    fn keys_maps_and_implicit_ranges_carry_over_to_later_segments() {
        let segments = plan(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:7\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"/k\"\n#EXT-X-MAP:URI=\"init.mp4\"\n\
             #EXT-X-BYTERANGE:100@0\n#EXTINF:2,\nall.m4s\n\
             #EXT-X-BYTERANGE:50\n#EXTINF:2,\nall.m4s\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"/k2\",IV=0x000102030405060708090a0b0c0d0e0f\n\
             #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nother.m4s\n\
             #EXT-X-KEY:METHOD=NONE\n#EXTINF:2,\nclear.m4s\n#EXT-X-ENDLIST\n",
        )
        .unwrap();

        assert_eq!(segments[0].resource.range, Some((0, 99)));
        assert_eq!(segments[1].resource.range, Some((100, 149)));
        assert_eq!(segments[2].resource.range, None);
        let init = segments[0].init.as_ref().unwrap();
        assert_eq!(init.url.as_str(), "https://cdn.example/v/init.mp4");
        // The repeated, unchanged map adds no second init section.
        assert!(segments[1..].iter().all(|segment| segment.init.is_none()));
        let key = |i: usize| segments[i].key.clone().unwrap();
        assert_eq!(key(0).uri.as_str(), "https://cdn.example/k");
        assert_eq!(key(1).iv, 8u128.to_be_bytes(), "IV = media sequence number");
        assert_eq!(key(2).uri.as_str(), "https://cdn.example/k2");
        assert_eq!(
            key(2).iv,
            0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0fu128.to_be_bytes()
        );
        assert_eq!(segments[3].key, None);
    }

    #[test]
    fn discontinuities_and_unreadable_key_tags_are_refused() {
        for (tags, expected) in [
            ("#EXT-X-DISCONTINUITY", "discontinuities"),
            ("#EXT-X-MAP:URI=\"other.mp4\"", "discontinuities"),
            ("#EXT-X-KEY:URI=\"k\"", "EXT-X-KEY"),
            ("#EXT-X-KEY:URI=\"a,METHOD=NONE\"", "EXT-X-KEY"),
        ] {
            let result = plan(&format!(
                "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"init.mp4\"\n\
                 #EXTINF:2,\na.m4s\n{tags}\n#EXTINF:2,\nb.m4s\n#EXT-X-ENDLIST\n"
            ));
            assert!(
                matches!(&result, Err(DownloadError::Stream(message)) if message.contains(expected)),
                "{tags}: {result:?}"
            );
        }
    }

    #[test]
    fn live_and_drm_playlists_are_refused() {
        let live = plan("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n");
        assert!(matches!(live, Err(DownloadError::Stream(message)) if message.contains("live")));

        let drm = plan(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
             #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
             #EXTINF:2,\na.ts\n#EXT-X-ENDLIST\n",
        );
        assert!(matches!(drm, Err(DownloadError::Drm { scheme }) if scheme == "FairPlay"));
    }
}
