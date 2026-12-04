mod job;
mod retry;
mod table;

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use fs4::tokio::AsyncFileExt;
use rd_core::plugin::{DownloadCtx, DownloadError, DownloadOutcome, Downloader};
use rd_core::{Chunk, DownloadState, FileExistsPolicy, HttpState, Transfer};
use rd_net::reqwest::header::{CONTENT_RANGE, ETAG, HeaderName, IF_RANGE, LAST_MODIFIED, RANGE};
use rd_net::reqwest::{Client, Response, StatusCode};
use tokio::fs;
use url::Url;

use job::Job;
pub use retry::RetryPolicy;
use retry::{Backoff, Failure};
use table::ChunkTable;

/// Files up to this size are fetched over one connection (R16).
const MIN_CHUNKED_SIZE: u64 = 1024 * 1024;
const MAX_CONNECTIONS: u32 = 16;
/// Headers that must not follow a redirect to another origin.
const CREDENTIAL_HEADERS: [&str; 3] = ["authorization", "cookie", "proxy-authorization"];

/// Chunked HTTP(S) download into `ctx.part_path` (which must end in `.part`), renamed when complete.
pub struct HttpDownloader {
    client: Client,
    connections: usize,
    file_exists: FileExistsPolicy,
    retry: RetryPolicy,
}

impl HttpDownloader {
    /// `connections` is clamped to 1..=16.
    pub fn new(
        client: Client,
        connections: u32,
        file_exists: FileExistsPolicy,
        retry: RetryPolicy,
    ) -> Self {
        Self {
            client,
            connections: connections.clamp(1, MAX_CONNECTIONS) as usize,
            file_exists,
            retry,
        }
    }

    async fn probe(&self, url: &Url, headers: &[(String, String)]) -> Result<Probe, DownloadError> {
        let mut backoff = Backoff::new(self.retry);
        loop {
            match send_get(&self.client, url, headers, Some((0, None)), None).await {
                Ok(response) => return Probe::new(response),
                Err(failure) => backoff.wait(failure).await?,
            }
        }
    }

    /// Resumes from `ctx.state` when the server still serves the same file, else starts over from zero.
    async fn prepare(
        &self,
        url: &Url,
        probe: Probe,
        ctx: &DownloadCtx,
    ) -> Result<(Job, Option<Response>), DownloadError> {
        let final_url = probe.response.url().clone();
        let meta = HttpState {
            final_url: Some(final_url.clone()),
            size: probe.size,
            etag: probe.etag,
            last_modified: probe.last_modified,
            chunks: Vec::new(),
        };
        let stored = match &*lock(&ctx.state) {
            Some(DownloadState::Http(state)) => Some(state.clone()),
            _ => None,
        };
        let part_len = fs::metadata(&ctx.part_path).await.ok().map(|m| m.len());
        let resumable = stored.filter(|state| {
            probe.ranged
                && meta
                    .size
                    .is_some_and(|size| table::covers(&state.chunks, size))
                && part_len == meta.size
                && state.size == meta.size
                && state.etag == meta.etag
                && state.last_modified == meta.last_modified
        });
        let (chunks, first) = match resumable {
            Some(state) => (state.chunks, None),
            None => {
                create_part(&ctx.part_path, meta.size, probe.ranged).await?;
                (
                    self.fresh_chunks(meta.size, probe.ranged),
                    Some(probe.response),
                )
            }
        };
        let done = chunks.iter().map(|chunk| chunk.done).sum();
        ctx.downloaded.store(done, Ordering::Relaxed);
        let published = if probe.ranged {
            chunks.clone()
        } else {
            Vec::new()
        };
        *lock(&ctx.state) = Some(DownloadState::Http(HttpState {
            chunks: published,
            ..meta.clone()
        }));
        let headers = if final_url.origin() == url.origin() {
            ctx.headers.clone()
        } else {
            without_credentials(&ctx.headers)
        };
        let job = Job {
            client: self.client.clone(),
            url: final_url,
            headers,
            ranged: probe.ranged,
            part_path: ctx.part_path.clone(),
            retry: self.retry,
            table: Mutex::new(ChunkTable::new(chunks)),
            meta,
            state: Arc::clone(&ctx.state),
            downloaded: Arc::clone(&ctx.downloaded),
        };
        Ok((job, first))
    }

    fn fresh_chunks(&self, size: Option<u64>, ranged: bool) -> Vec<Chunk> {
        // Unknown size: one open-ended chunk, closed when the body ends.
        let size = size.unwrap_or(u64::MAX);
        let count = if ranged && size > MIN_CHUNKED_SIZE {
            self.connections as u64
        } else {
            1
        };
        (0..count)
            .map(|n| Chunk {
                start: size / count * n,
                end: if n + 1 == count {
                    size
                } else {
                    size / count * (n + 1)
                },
                done: 0,
            })
            .collect()
    }
}

#[async_trait]
impl Downloader for HttpDownloader {
    fn protocol(&self) -> &'static str {
        "http"
    }

    async fn download(
        &self,
        transfer: &Transfer,
        ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError> {
        let Transfer::Http { url } = transfer else {
            return Err(DownloadError::Unsupported(transfer.protocol().to_owned()));
        };
        if ctx.part_path.extension() != Some(OsStr::new("part")) {
            return Err(DownloadError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("part file must end in .part: {}", ctx.part_path.display()),
            )));
        }
        let target = ctx.part_path.with_extension("");
        if self.file_exists == FileExistsPolicy::Skip && fs::try_exists(&target).await? {
            return Ok(DownloadOutcome::Skipped { path: target });
        }
        let probe = self.probe(url, &ctx.headers).await?;
        let connections = if probe.ranged { self.connections } else { 1 };
        let (job, first) = self.prepare(url, probe, ctx).await?;
        Arc::new(job).run(connections, first).await?;
        let path = match self.file_exists {
            FileExistsPolicy::Overwrite => {
                fs::rename(&ctx.part_path, &target).await?;
                target
            }
            // shortcut: Ask behaves like Rename until the UI can ask (T4+); Skip lands here only when
            // the file appeared during the download.
            FileExistsPolicy::Rename | FileExistsPolicy::Ask | FileExistsPolicy::Skip => {
                move_to_free_name(&ctx.part_path, &target).await?
            }
        };
        Ok(DownloadOutcome::Completed { path })
    }
}

/// What the first request (`Range: bytes=0-`) tells about the file.
struct Probe {
    response: Response,
    /// 206 starting at byte 0 with a known total size.
    ranged: bool,
    size: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
}

impl Probe {
    fn new(response: Response) -> Result<Self, DownloadError> {
        let header = |name: HeaderName| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let (ranged, size) = match response.status() {
            // `bytes=0-` is unsatisfiable only for an empty file.
            StatusCode::RANGE_NOT_SATISFIABLE => (false, Some(0)),
            StatusCode::PARTIAL_CONTENT => match content_range(&response) {
                Some((0, total)) => (true, Some(total)),
                _ => return Err(wrong_range()),
            },
            _ => (false, response.content_length()),
        };
        Ok(Self {
            ranged,
            size,
            etag: header(ETAG),
            last_modified: header(LAST_MODIFIED),
            response,
        })
    }
}

/// `(first byte, total size)` from `Content-Range: bytes a-b/total`.
fn content_range(response: &Response) -> Option<(u64, u64)> {
    let value = response.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (first, _) = range.split_once('-')?;
    Some((first.parse().ok()?, total.parse().ok()?))
}

fn wrong_range() -> DownloadError {
    DownloadError::Network("server sent another byte range or file than requested".to_owned())
}

/// Creates (or truncates) the part file after checking the free disk space, and preallocates it
/// when chunks are written at their offsets.
async fn create_part(path: &Path, size: Option<u64>, preallocate: bool) -> io::Result<()> {
    let file = fs::File::create(path).await?;
    let Some(size) = size else {
        return Ok(());
    };
    let free = fs4::available_space(path)?;
    if size > free {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!("not enough disk space: {size} bytes needed, {free} bytes free"),
        ));
    }
    if preallocate {
        file.allocate(size).await?;
    }
    Ok(())
}

fn without_credentials(headers: &[(String, String)]) -> Vec<(String, String)> {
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

/// GET with the item's headers and an optional `(from, to)` byte range (guarded by `if_range`);
/// 5xx/429 are transient. 416 passes through for the open `bytes=0-` probe of an empty file.
async fn send_get(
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

/// A poisoned lock is used as is: writers only assign plain values, so the data stays consistent.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
