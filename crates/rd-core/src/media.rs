use serde::{Deserialize, Serialize};
use url::Url;

use crate::AccountId;

/// Result of one extractor run (02 B2).
#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    /// More URLs to feed back into the pipeline (folder, playlist, page, link protector).
    Links(Vec<Url>),
    /// Final items: each is directly downloadable.
    Items(Vec<MediaItem>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    pub source_url: Url,
    pub title: String,
    pub file_name: String,
    pub size: Option<u64>,
    /// At least one, sorted best first.
    pub variants: Vec<Variant>,
    pub selected: usize,
    pub package_hint: Option<String>,
    /// Referer, cookies, user agent to use for the download. The store drops `Cookie` and
    /// `Authorization` on save (secrets belong in the keychain, Q12).
    pub headers: Vec<(String, String)>,
    /// Found by the page scan or an extractor rather than chosen by the user: downloaded with the
    /// guarded client, which refuses local addresses (Q-313). Set by the pipeline.
    #[serde(default)]
    pub restricted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Variant {
    pub label: String,
    pub transfer: Transfer,
    pub height: Option<u32>,
    pub bitrate: Option<u64>,
    pub codecs: Option<String>,
    pub container: String,
    /// Bytes this variant downloads, exact or estimated (bitrate × duration); `None` when unknown.
    #[serde(default)]
    pub size: Option<u64>,
    /// Sound only (no video stream), offered as "Audio only" next to the video variants.
    #[serde(default)]
    pub audio_only: bool,
}

/// What to download, as data. The engine picks the `Downloader` by [`Transfer::protocol`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "kebab-case")]
pub enum Transfer {
    Http {
        url: Url,
    },
    Hls {
        master_or_media: Url,
        variant_id: String,
    },
    Dash {
        mpd: Url,
        video: Option<String>,
        audio: Option<String>,
    },
    Separate {
        video: Box<Transfer>,
        audio: Box<Transfer>,
    },
    YtDlp {
        url: Url,
        format: String,
        /// The site account the link needed (04 Q-327): its cookies are passed from the first run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<AccountId>,
    },
    /// Any other protocol: a plugin's own transfer, or one stored by a newer version.
    /// Keeps all fields, so a load → save round trip loses nothing.
    /// A known protocol with broken data is a load error, not an `Other`.
    #[serde(untagged)]
    Other {
        #[serde(deserialize_with = "unknown_protocol")]
        protocol: String,
        #[serde(flatten)]
        data: serde_json::Map<String, serde_json::Value>,
    },
}

/// Protocol keys of the built-in variants above; keep in sync (tested).
const KNOWN_PROTOCOLS: [&str; 5] = ["http", "hls", "dash", "separate", "yt-dlp"];

fn unknown_protocol<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let protocol = String::deserialize(d)?;
    if KNOWN_PROTOCOLS.contains(&protocol.as_str()) {
        return Err(serde::de::Error::custom(format!(
            "invalid data for protocol `{protocol}`"
        )));
    }
    Ok(protocol)
}

impl Transfer {
    pub fn protocol(&self) -> &str {
        match self {
            Self::Http { .. } => "http",
            Self::Hls { .. } => "hls",
            Self::Dash { .. } => "dash",
            Self::Separate { .. } => "separate",
            Self::YtDlp { .. } => "yt-dlp",
            Self::Other { protocol, .. } => protocol,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_protocol_with_bad_data_is_an_error_not_other() {
        for json in [
            r#"{"protocol":"http","url":"not a url"}"#,
            r#"{"protocol":"http"}"#,
            r#"{"protocol":"hls","variant_id":"x"}"#,
        ] {
            assert!(serde_json::from_str::<Transfer>(json).is_err(), "{json}");
        }
    }

    #[test]
    fn variants_stored_before_size_and_audio_only_still_load() {
        let json = r#"{"label":"720p","transfer":{"protocol":"http","url":"https://example.com/a"},
            "height":720,"bitrate":null,"codecs":null,"container":"mp4"}"#;
        let variant: Variant = serde_json::from_str(json).unwrap();
        assert_eq!((variant.size, variant.audio_only), (None, false));
    }

    #[test]
    fn yt_dlp_transfers_stored_before_accounts_still_load_and_save_unchanged() {
        let json = r#"{"protocol":"yt-dlp","url":"https://youtu.be/a","format":"18"}"#;
        let transfer: Transfer = serde_json::from_str(json).unwrap();
        assert!(matches!(transfer, Transfer::YtDlp { account: None, .. }));
        assert_eq!(serde_json::to_string(&transfer).unwrap(), json);
    }

    #[test]
    fn known_protocols_match_the_variants() {
        let url = Url::parse("https://example.com/a").unwrap();
        let http = Transfer::Http { url: url.clone() };
        let variants = [
            http.clone(),
            Transfer::Hls {
                master_or_media: url.clone(),
                variant_id: String::new(),
            },
            Transfer::Dash {
                mpd: url.clone(),
                video: None,
                audio: None,
            },
            Transfer::Separate {
                video: Box::new(http.clone()),
                audio: Box::new(http),
            },
            Transfer::YtDlp {
                url,
                format: String::new(),
                account: None,
            },
        ];
        let keys: Vec<&str> = variants.iter().map(Transfer::protocol).collect();
        assert_eq!(keys, KNOWN_PROTOCOLS);
    }
}
