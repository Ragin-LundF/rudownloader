//! Site accounts (04 R1, R2): which login a site's links may use. Settings hold only where the login
//! comes from (browser and profile, or the name of an imported file), never cookies.

use std::fmt;

use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

/// Generated, never user text, so it is safe as a file name (`<id>.cookies.txt`); a hand-edited
/// settings file with anything but a UUID fails to parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountId(Uuid);

impl AccountId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

/// One login for one site. The order of `Settings::accounts` is the user's order (R4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    /// [`Site::key`], e.g. `"youtube"`.
    pub site: String,
    pub enabled: bool,
    pub source: AccountSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum AccountSource {
    /// Read live from the browser on every run (Q-328).
    Browser {
        browser: Browser,
        /// Browser profile name; `None` = the browser's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
    },
    /// An imported cookies.txt; the copy lives in the app's accounts folder under the account id.
    /// `file_name` is the picked file's name, for display only.
    CookieFile { file_name: String },
    /// A source type from a newer version, kept as read so saving writes it back unchanged; such
    /// accounts are skipped, so the app still starts.
    #[serde(untagged)]
    Other(toml::Value),
}

/// The browsers offered in v1 (Q-325); the serialised names are yt-dlp's browser names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Browser {
    Chrome,
    Brave,
    Edge,
    Firefox,
    Safari,
    /// A browser from a newer version, with its name as read; such accounts are skipped, so the
    /// app still starts.
    Unknown(String),
}

impl Browser {
    /// yt-dlp's name of the browser.
    pub fn name(&self) -> &str {
        match self {
            Browser::Chrome => "chrome",
            Browser::Brave => "brave",
            Browser::Edge => "edge",
            Browser::Firefox => "firefox",
            Browser::Safari => "safari",
            Browser::Unknown(name) => name,
        }
    }
}

impl Serialize for Browser {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for Browser {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(match name.as_str() {
            "chrome" => Browser::Chrome,
            "brave" => Browser::Brave,
            "edge" => Browser::Edge,
            "firefox" => Browser::Firefox,
            "safari" => Browser::Safari,
            _ => Browser::Unknown(name),
        })
    }
}

/// A site accounts can be added for. Adding a site = one row in [`SITES`] plus its check.
#[derive(Debug, PartialEq, Eq)]
pub struct Site {
    pub key: &'static str,
    /// Registrable domains; their subdomains match too (`music.youtube.com`).
    pub hosts: &'static [&'static str],
}

pub const SITES: &[Site] = &[Site {
    key: "youtube",
    hosts: &["youtube.com", "youtu.be", "youtube-nocookie.com"],
}];

impl Site {
    pub fn by_key(key: &str) -> Option<&'static Site> {
        SITES.iter().find(|site| site.key == key)
    }

    /// The site whose hosts cover the URL's host.
    pub fn for_url(url: &Url) -> Option<&'static Site> {
        let host = url.host_str()?;
        SITES.iter().find(|site| site.matches_host(host))
    }

    /// Exact host or a subdomain of one, by labels: `notyoutube.com` and `youtube.com.evil.example`
    /// do not match. Case and a trailing dot are ignored.
    pub fn matches_host(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.hosts.iter().any(|known| {
            host == *known
                || host
                    .strip_suffix(known)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site_of(url: &str) -> Option<&'static str> {
        Site::for_url(&Url::parse(url).unwrap()).map(|site| site.key)
    }

    #[test]
    fn hosts_match_by_labels_not_by_substring() {
        assert_eq!(
            site_of("https://music.youtube.com/watch?v=x"),
            Some("youtube")
        );
        assert_eq!(
            site_of("https://WWW.YouTube.com./watch?v=x"),
            Some("youtube")
        );
        assert_eq!(site_of("https://youtu.be/x"), Some("youtube"));
        assert_eq!(
            site_of("https://www.youtube-nocookie.com/embed/x"),
            Some("youtube")
        );
        assert_eq!(site_of("https://notyoutube.com/watch?v=x"), None);
        assert_eq!(site_of("https://youtube.com.evil.example/watch?v=x"), None);
        assert_eq!(
            site_of("https://evil.example/?u=https://youtube.com/"),
            None
        );
    }

    #[test]
    fn account_ids_are_unique_uuids_and_reject_other_text() {
        assert_ne!(AccountId::generate(), AccountId::generate());
        assert!(serde_json::from_str::<AccountId>(r#""../../etc/passwd""#).is_err());
    }
}
