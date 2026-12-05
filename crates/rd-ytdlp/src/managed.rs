//! The app-managed yt-dlp (02 B8, Q2): the standalone binary of a GitHub release, checked against the
//! release's `SHA2-256SUMS` before it replaces the managed copy (03 NFR Security).

use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use rd_net::Client;
use rd_net::reqwest::header::ACCEPT;
use rd_net::reqwest::redirect::{Attempt, Policy};
use rd_net::reqwest::{RequestBuilder, Response};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use url::Url;

const GITHUB_LATEST: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";
const GITHUB_DOWNLOADS: &str = "https://github.com/yt-dlp/yt-dlp/releases/download/";
const SUMS_FILE: &str = "SHA2-256SUMS";
/// Caps against a hostile or broken server: the release JSON and the checksum list are a few KiB,
/// the binary about 35 MiB.
const MAX_TEXT_BYTES: u64 = 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 200 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;

/// The release asset for this platform. shortcut: macOS only (Q15); add the Linux/Windows asset names
/// when those builds follow.
const ASSET: Option<&str> = if cfg!(target_os = "macos") {
    Some("yt-dlp_macos")
} else {
    None
};

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("there is no yt-dlp build for this platform")]
    UnsupportedPlatform,
    #[error("yt-dlp release request failed: {0}")]
    Network(#[from] rd_net::reqwest::Error),
    #[error("unexpected yt-dlp release data: {0}")]
    BadRelease(String),
    #[error("{0} is not listed in {SUMS_FILE}")]
    MissingChecksum(String),
    #[error("{file} is larger than {limit} bytes")]
    TooLarge { file: String, limit: u64 },
    #[error("checksum mismatch for {file}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Deserialize)]
struct LatestRelease {
    tag_name: String,
}

/// Where yt-dlp releases come from: GitHub in the app, a local server in tests.
#[derive(Debug, Clone)]
pub struct Releases {
    latest: Url,
    downloads: Url,
}

impl Releases {
    pub fn github() -> Self {
        // Constants that parse.
        #[allow(clippy::unwrap_used)]
        Self::new(
            Url::parse(GITHUB_LATEST).unwrap(),
            Url::parse(GITHUB_DOWNLOADS).unwrap(),
        )
    }

    /// `latest` answers like GitHub's "latest release" API (`{"tag_name": …}`); `downloads` (ending in
    /// `/`) serves `<tag>/<file>`. Requests go to HTTPS URLs only; plain HTTP is allowed to a loopback
    /// address so tests can use a local server. Redirects must stay on HTTPS either way.
    pub fn new(latest: Url, downloads: Url) -> Self {
        Self { latest, downloads }
    }

    /// The tag of the latest release, which is also its version (e.g. `2026.11.23`).
    /// Uses its own client (no shared cookies, HTTPS-only redirects).
    pub async fn latest_tag(&self) -> Result<String, InstallError> {
        let client = release_client()?;
        let request = get(&client, &self.latest)?.header(ACCEPT, "application/vnd.github+json");
        let body = read_capped(request.send().await?.error_for_status()?, "release info").await?;
        let release: LatestRelease = serde_json::from_slice(&body)
            .map_err(|error| InstallError::BadRelease(error.to_string()))?;
        valid_tag(&release.tag_name)?;
        Ok(release.tag_name)
    }

    /// Downloads release `tag`'s binary to `target` (folder created if needed): written to a temp file
    /// beside it, verified, made executable, then renamed over `target`. On any error `target` is
    /// unchanged and the temp file removed.
    pub async fn install(&self, tag: &str, target: &Path) -> Result<(), InstallError> {
        let asset = ASSET.ok_or(InstallError::UnsupportedPlatform)?;
        valid_tag(tag)?;
        let release = self.downloads.join(&format!("{tag}/")).map_err(bad)?;
        let sums_url = release.join(SUMS_FILE).map_err(bad)?;
        let client = release_client()?;
        let sums = get(&client, &sums_url)?.send().await?.error_for_status()?;
        let sums = String::from_utf8_lossy(&read_capped(sums, SUMS_FILE).await?).into_owned();
        let expected = checksum_for(&sums, asset)
            .ok_or_else(|| InstallError::MissingChecksum(asset.into()))?;
        let binary_url = release.join(asset).map_err(bad)?;
        let response = get(&client, &binary_url)?
            .send()
            .await?
            .error_for_status()?;
        if let Some(folder) = target.parent() {
            fs::create_dir_all(folder).await?;
        }
        let temp = target.with_extension("download");
        let result = async {
            write_verified(response, &temp, asset, &expected).await?;
            fs::rename(&temp, target).await?;
            Ok(())
        }
        .await;
        if result.is_err() {
            // Nothing to clean up if the file was never created or already renamed.
            let _ = fs::remove_file(&temp).await;
        }
        result
    }
}

/// True if `latest` is a higher dotted version than `installed` (`2026.11.23` > `2026.9.1`). Versions
/// that are not dotted numbers never count as newer, so an odd build is not "updated" in a loop.
pub fn is_newer(latest: &str, installed: &str) -> bool {
    let parts = |version: &str| {
        version
            .split('.')
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
            .ok()
    };
    match (parts(latest), parts(installed)) {
        (Some(latest), Some(installed)) => latest > installed,
        _ => false,
    }
}

/// A client of its own: the app's shared one keeps cookies and follows any redirect, while a release
/// must never be fetched over plain HTTP, where the checksum and the binary could both be swapped.
fn release_client() -> Result<Client, InstallError> {
    let client = Client::builder()
        .user_agent(concat!("RuDownloader/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(30))
        .redirect(Policy::custom(https_redirects_only))
        .build()?;
    Ok(client)
}

/// Refuses a redirect hop before it is requested unless it is HTTPS.
fn https_redirects_only(attempt: Attempt) -> rd_net::reqwest::redirect::Action {
    if attempt.url().scheme() != "https" {
        let refused = format!("refused redirect to non-HTTPS {}", attempt.url());
        return attempt.error(refused);
    }
    if attempt.previous().len() > MAX_REDIRECTS {
        return attempt.error("too many redirects");
    }
    attempt.follow()
}

fn get(client: &Client, url: &Url) -> Result<RequestBuilder, InstallError> {
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(InstallError::BadRelease(format!("not an HTTPS URL: {url}")));
    }
    Ok(client.get(url.clone()))
}

fn within(size: u64, file: &str, limit: u64) -> Result<(), InstallError> {
    if size > limit {
        return Err(InstallError::TooLarge {
            file: file.to_owned(),
            limit,
        });
    }
    Ok(())
}

/// Reads a small body (release JSON, checksum list) up to [`MAX_TEXT_BYTES`].
async fn read_capped(mut response: Response, file: &str) -> Result<Vec<u8>, InstallError> {
    within(response.content_length().unwrap_or(0), file, MAX_TEXT_BYTES)?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        within(body.len() as u64, file, MAX_TEXT_BYTES)?;
    }
    Ok(body)
}

/// The tag becomes part of the download URL: only plain version characters are allowed.
fn valid_tag(tag: &str) -> Result<(), InstallError> {
    let plain = tag
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if tag.is_empty() || tag.starts_with('.') || !plain {
        return Err(InstallError::BadRelease(format!("invalid tag {tag:?}")));
    }
    Ok(())
}

fn bad(error: url::ParseError) -> InstallError {
    InstallError::BadRelease(error.to_string())
}

/// The lowercase hex SHA-256 of `file` in a `sha256sum` listing (`<hash>  <name>`, `*` = binary mode).
fn checksum_for(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name);
        let hex = hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit());
        (name == file && hex).then(|| hash.to_ascii_lowercase())
    })
}

async fn write_verified(
    mut response: Response,
    temp: &Path,
    file: &str,
    expected: &str,
) -> Result<(), InstallError> {
    within(
        response.content_length().unwrap_or(0),
        file,
        MAX_BINARY_BYTES,
    )?;
    // A stale temp file from a crashed install is replaced; create_new never writes through a link.
    match fs::remove_file(temp).await {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp)
        .await?;
    let mut hasher = Sha256::new();
    let mut written = 0u64;
    while let Some(chunk) = response.chunk().await? {
        written += chunk.len() as u64;
        within(written, file, MAX_BINARY_BYTES)?;
        hasher.update(&chunk);
        out.write_all(&chunk).await?;
    }
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual != expected {
        return Err(InstallError::ChecksumMismatch {
            file: file.to_owned(),
            expected: expected.to_owned(),
            actual,
        });
    }
    out.sync_all().await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp, std::fs::Permissions::from_mode(0o755)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_listing_is_parsed_by_exact_name() {
        let hash = "AB".repeat(32);
        let sums = format!(
            "{zero}  yt-dlp_macos.zip\n{hash} *yt-dlp_macos\nnot a line\nshort  yt-dlp\n",
            zero = "0".repeat(64)
        );

        assert_eq!(checksum_for(&sums, "yt-dlp_macos"), Some("ab".repeat(32)));
        assert_eq!(checksum_for(&sums, "yt-dlp"), None);
        assert_eq!(checksum_for(&sums, "yt-dlp_linux"), None);
    }

    #[test]
    fn newer_compares_dotted_numbers() {
        assert!(is_newer("2026.11.23", "2026.9.30"));
        assert!(is_newer("2026.11.23.1", "2026.11.23"));
        assert!(!is_newer("2026.11.23", "2026.11.23"));
        assert!(!is_newer("2026.1.1", "2026.11.23.123456"));
        assert!(!is_newer("2026.11.23", "unknown"));
    }

    #[test]
    fn tags_that_could_change_the_url_path_are_refused() {
        assert!(valid_tag("2026.11.23").is_ok());
        for tag in ["", "..", "../x", "a/b", "a?b", "a%2f"] {
            assert!(valid_tag(tag).is_err(), "{tag}");
        }
    }
}
