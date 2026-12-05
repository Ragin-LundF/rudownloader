use std::time::Duration;

use async_trait::async_trait;
use rd_core::plugin::{ExtractError, Extractor, ResolveCtx};
use rd_core::{Resolved, Transfer};
use url::Url;

use crate::cookies::{AccountCallback, AccountUse, CookieSource, run_with_cookies};
use crate::formats::{Info, resolved};
use crate::tool::{YtDlp, YtDlpError, stderr_tail};

/// Hosts that go straight to yt-dlp without the generic probe (02 B3); keep in sync with [`DOMAINS`].
/// shortcut: fixed list; make it configurable when the settings page offers it.
const HOSTS: &[&str] = &[
    r"^https?://([a-z0-9-]+\.)*(youtube\.com|youtube-nocookie\.com|youtu\.be|vimeo\.com|dailymotion\.com|twitch\.tv|soundcloud\.com)(/|$)",
];
const DOMAINS: [&str; 7] = [
    "youtube.com",
    "youtube-nocookie.com",
    "youtu.be",
    "vimeo.com",
    "dailymotion.com",
    "twitch.tv",
    "soundcloud.com",
];
const ANY_HTTP: &[&str] = &["^https?://"];
/// yt-dlp needs more than the pipeline's default 30 s for some sites (02 B10).
const TIMEOUT: Duration = Duration::from_secs(60);

/// Resolves pages with yt-dlp (02 B8). Two instances sit in the registry (02 B3): [`Self::hosts`]
/// above the generic probe for known hosts, and [`Self::fallback`] below it for every other http(s)
/// URL. The pipeline only reaches the fallback when the probe returned `Unsupported`, i.e. found an
/// HTML page.
///
/// shortcut: `--ignore-config` also drops a user's proxy and cookie options, and `ctx` headers are not
/// passed; add settings for them when users ask.
pub struct YtDlpExtractor {
    ytdlp: YtDlp,
    patterns: &'static [&'static str],
    priority: i32,
    /// The fallback leaves known hosts alone: the `hosts` instance already ran yt-dlp for them.
    skip_known_hosts: bool,
    cookies: Vec<CookieSource>,
    on_account_use: Option<AccountCallback>,
}

impl YtDlpExtractor {
    /// Between native site extractors (priority 0) and the generic probe (-100).
    pub fn hosts(ytdlp: YtDlp) -> Self {
        Self {
            ytdlp,
            patterns: HOSTS,
            priority: -50,
            skip_known_hosts: false,
            cookies: Vec::new(),
            on_account_use: None,
        }
    }

    /// Accounts in the user's order, for the [`Self::hosts`] instance only: the fallback never runs
    /// yt-dlp for an account's site (all are known hosts), so it never passes cookies.
    /// `on_account_use` hears what each [`Extractor::resolve`] did with an account.
    pub fn with_cookies(
        mut self,
        cookies: Vec<CookieSource>,
        on_account_use: AccountCallback,
    ) -> Self {
        self.cookies = cookies;
        self.on_account_use = Some(on_account_use);
        self
    }

    /// Below the generic probe.
    pub fn fallback(ytdlp: YtDlp) -> Self {
        Self {
            ytdlp,
            patterns: ANY_HTTP,
            priority: -200,
            skip_known_hosts: true,
            cookies: Vec::new(),
            on_account_use: None,
        }
    }
}

#[async_trait]
impl Extractor for YtDlpExtractor {
    fn id(&self) -> &'static str {
        "yt-dlp"
    }

    fn patterns(&self) -> &[&'static str] {
        self.patterns
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn timeout(&self) -> Option<Duration> {
        Some(TIMEOUT)
    }

    async fn resolve(&self, url: &Url, ctx: &ResolveCtx) -> Result<Resolved, ExtractError> {
        let (result, used) = self.resolve_with_account(url, ctx).await;
        if let (Some(used), Some(callback)) = (used, &self.on_account_use) {
            callback(url, used);
        }
        result
    }
}

impl YtDlpExtractor {
    /// [`Extractor::resolve`] that also says whether the link needed an account (Q-327). The
    /// account that worked is remembered in the items' transfers, so their downloads use it at once.
    pub async fn resolve_with_account(
        &self,
        url: &Url,
        ctx: &ResolveCtx,
    ) -> (Result<Resolved, ExtractError>, Option<AccountUse>) {
        if !ctx.settings.ytdlp_enabled || (self.skip_known_hosts && is_known_host(url)) {
            return (Err(ExtractError::Unsupported), None);
        }
        let mut args = vec!["-J", "--flat-playlist"];
        if is_video_in_playlist(url) {
            args.push("--no-playlist");
        }
        args.extend(["--", url.as_str()]);
        let (output, used) = run_with_cookies(&self.cookies, url, None, |cookies| {
            let args = &args;
            async move {
                match self.ytdlp.output(&cookies, args).await {
                    Ok(output) if output.status.success() => (Ok(output.stdout), output.stderr),
                    Ok(output) => (
                        Err(YtDlpError::Failed(stderr_tail(&output.stderr))),
                        output.stderr,
                    ),
                    Err(error) => (Err(error), Vec::new()),
                }
            }
        })
        .await;
        let result = output
            .map_err(|error| match error {
                YtDlpError::NotInstalled => ExtractError::Unsupported,
                YtDlpError::Failed(message) => extract_error(&message),
            })
            .and_then(|stdout| {
                serde_json::from_slice::<Info>(&stdout)
                    .map_err(|error| ExtractError::Parse(error.to_string()))
            })
            .and_then(|info| resolved(info, url, ctx.settings.preferred_video_quality))
            .map(|found| remember(found, used));
        (result, used)
    }
}

fn remember(mut found: Resolved, used: Option<AccountUse>) -> Resolved {
    let (Some(AccountUse::Used(id)), Resolved::Items(items)) = (used, &mut found) else {
        return found;
    };
    let transfers = items.iter_mut().flat_map(|item| &mut item.variants);
    for variant in transfers {
        if let Transfer::YtDlp { account, .. } = &mut variant.transfer {
            *account = Some(id);
        }
    }
    found
}

fn is_known_host(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    DOMAINS.iter().any(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// `watch?v=…&list=…` or `youtu.be/…?list=…`: the video is meant, not the whole playlist.
fn is_video_in_playlist(url: &Url) -> bool {
    let has = |key: &str| url.query_pairs().any(|(name, _)| name == key);
    has("list") && (has("v") || url.host_str() == Some("youtu.be"))
}

/// Maps the last `ERROR:` line to what the UI shows. Only definite answers about the video stop the
/// pipeline; anything else (unsupported URL, no formats, extractor bugs, network) is `Unsupported`,
/// so the page scan can still try (02 B4 step 3).
pub(crate) fn extract_error(stderr: &str) -> ExtractError {
    let Some(line) = stderr
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("ERROR:"))
    else {
        return ExtractError::Unsupported;
    };
    // `[youtube] id: message`: the id could contain any word.
    let line = line.trim();
    let message = line
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .map_or(line, |(_, rest)| {
            rest.split_once(": ").map_or(rest, |(_, text)| text)
        })
        .to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| message.contains(needle));
    if message
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word == "drm")
    {
        ExtractError::Drm {
            scheme: "unknown".to_owned(),
        }
    } else if has(&[
        "your country",
        "geo restrict",
        "geo-restrict",
        "your region",
    ]) {
        ExtractError::GeoBlocked
    } else if has(&[
        "private video",
        "video is private",
        "unavailable",
        "not available",
        "removed",
        "deleted",
        "does not exist",
    ]) {
        ExtractError::Offline
    } else if has(&["sign in", "log in", "login", "members-only", "members only"]) {
        ExtractError::NeedsLogin
    } else {
        ExtractError::Unsupported
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_error_line_maps_to_definite_answers_else_unsupported() {
        let cases = [
            (
                include_str!("../tests/fixtures/unavailable.stderr"),
                "offline",
            ),
            (
                "ERROR: [youtube] x: Private video. Sign in if you've been granted access",
                "offline",
            ),
            (
                "ERROR: [youtube] x: Sign in to confirm your age. This video may be inappropriate",
                "login needed",
            ),
            (
                "ERROR: [vimeo] x: The uploader has not made this video available in your country",
                "not available in this country",
            ),
            (
                "ERROR: [x] y: This video is DRM protected",
                "DRM-protected (unknown), not supported",
            ),
            // Words in the id or in earlier lines do not count.
            ("ERROR: [youtube] aBdRm: Video unavailable", "offline"),
            (
                "ERROR: [a] sign in: This video is DRM protected",
                "DRM-protected (unknown), not supported",
            ),
            (
                "WARNING: login cookies expired\nERROR: Unsupported URL: https://example.com/",
                "unsupported",
            ),
            ("ERROR: [generic] x: No video formats found!", "unsupported"),
            (
                "ERROR: Unable to download webpage: timed out",
                "unsupported",
            ),
            ("Traceback (most recent call last):", "unsupported"),
        ];
        for (stderr, expected) in cases {
            assert_eq!(extract_error(stderr).to_string(), expected, "{stderr}");
        }
    }

    #[test]
    fn fallback_skips_known_hosts_and_videos_in_playlists_are_single() {
        let url = |text| Url::parse(text).unwrap();
        assert!(is_known_host(&url("https://www.youtube.com/watch?v=a")));
        assert!(is_known_host(&url("https://youtu.be/a")));
        assert!(!is_known_host(&url("https://notyoutube.com/a")));
        assert!(!is_known_host(&url("https://youtube.com.example/a")));

        assert!(is_video_in_playlist(&url(
            "https://www.youtube.com/watch?v=a&list=PL1"
        )));
        assert!(is_video_in_playlist(&url("https://youtu.be/a?list=PL1")));
        assert!(!is_video_in_playlist(&url(
            "https://www.youtube.com/playlist?list=PL1"
        )));
        assert!(!is_video_in_playlist(&url(
            "https://www.youtube.com/watch?v=a"
        )));
    }
}
