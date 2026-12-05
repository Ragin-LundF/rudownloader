//! Request and file helpers shared by the downloaders: retries, credential filtering, GET with ranges
//! and placing the finished file.

mod retry;

use std::io;
use std::path::{Path, PathBuf};

use rd_core::FileExistsPolicy;
use rd_core::plugin::{DownloadError, ExtractError};
use reqwest::header::{CONTENT_RANGE, IF_RANGE, RANGE};
use reqwest::{Client, Response, StatusCode};
use tokio::fs;
use url::Url;

pub use retry::{Backoff, Failure, RetryPolicy};

/// Headers that must not follow a redirect to another origin.
const CREDENTIAL_HEADERS: [&str; 3] = ["authorization", "cookie", "proxy-authorization"];

/// Moves a finished file to `target` following the file-exists policy; returns where it landed.
pub async fn place_file(
    policy: FileExistsPolicy,
    finished: &Path,
    target: &Path,
) -> io::Result<PathBuf> {
    match policy {
        FileExistsPolicy::Overwrite => {
            fs::rename(finished, target).await?;
            Ok(target.to_path_buf())
        }
        // shortcut: Ask behaves like Rename until the UI can ask (T4+); Skip lands here only when
        // the file appeared during the download.
        FileExistsPolicy::Rename | FileExistsPolicy::Ask | FileExistsPolicy::Skip => {
            move_to_free_name(finished, target).await
        }
    }
}

/// `(first byte, total size)` from `Content-Range: bytes a-b/total`.
pub fn content_range(response: &Response) -> Option<(u64, u64)> {
    let value = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (first, _) = range.split_once('-')?;
    Some((first.parse().ok()?, total.parse().ok()?))
}

/// The headers without credentials, for requests to another origin than the item's.
pub fn without_credentials(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| {
            !CREDENTIAL_HEADERS
                .iter()
                .any(|credential| name.eq_ignore_ascii_case(credential))
        })
        .cloned()
        .collect()
}

/// A failed request as an extractor error; a guarded refusal stays recognisable, so the user is
/// offered "Allow anyway" for it.
pub fn extract_error(error: reqwest::Error) -> ExtractError {
    if crate::refused_local(&error) {
        ExtractError::LocalAddress
    } else {
        ExtractError::Network(error.to_string())
    }
}

/// GET with the item's headers and an optional `(from, to)` byte range (guarded by `if_range`);
/// 5xx/429 are transient. 416 passes through for the open `bytes=0-` probe of an empty file.
pub async fn send_get(
    client: &Client,
    url: &Url,
    headers: &[(String, String)],
    range: Option<(u64, Option<u64>)>,
    if_range: Option<&str>,
) -> Result<Response, Failure> {
    let mut request = client.get(url.clone());
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some((from, to)) = range {
        let to = to.map(|to| to.to_string()).unwrap_or_default();
        request = request.header(RANGE, format!("bytes={from}-{to}"));
    }
    if let Some(validator) = if_range {
        request = request.header(IF_RANGE, validator);
    }
    let response = request.send().await?;
    let status = response.status();
    if status.is_success()
        || (status == StatusCode::RANGE_NOT_SATISFIABLE && range == Some((0, None)))
    {
        Ok(response)
    } else if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        Err(Failure::Transient(format!("HTTP {status}")))
    } else {
        Err(Failure::Fatal(DownloadError::Network(format!(
            "HTTP {status}"
        ))))
    }
}

/// Moves the part file to `target` or the first free `name (n).ext` beside it. The name is claimed
/// with `create_new` first, so a file another job just created there is never replaced.
async fn move_to_free_name(part: &Path, target: &Path) -> io::Result<PathBuf> {
    for n in 0u32.. {
        let candidate = if n == 0 {
            target.to_path_buf()
        } else {
            numbered(target, n)
        };
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
            .await
        {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
        if let Err(error) = fs::rename(part, &candidate).await {
            let _ = fs::remove_file(&candidate).await;
            return Err(error);
        }
        return Ok(candidate);
    }
    Err(io::Error::other("no free file name"))
}

/// Inserts ` (n)` before the first dot of the file name, so `x.part1.rar` becomes `x (1).part1.rar`
/// and multi-part archive names keep working.
fn numbered(target: &Path, n: u32) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let split = name
        .char_indices()
        .skip(1)
        .find(|&(_, c)| c == '.')
        .map_or(name.len(), |(at, _)| at);
    let (stem, extensions) = name.split_at(split);
    target.with_file_name(format!("{stem} ({n}){extensions}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_goes_before_the_first_dot_of_the_file_name() {
        let numbered = |name: &str| numbered(Path::new("/d").join(name).as_path(), 2);

        assert_eq!(numbered("x.part1.rar"), Path::new("/d/x (2).part1.rar"));
        assert_eq!(numbered("file.bin"), Path::new("/d/file (2).bin"));
        assert_eq!(numbered("README"), Path::new("/d/README (2)"));
        assert_eq!(numbered(".hidden"), Path::new("/d/.hidden (2)"));
    }
}
