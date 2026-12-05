mod job;
mod table;

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use fs4::tokio::AsyncFileExt;
use rd_core::plugin::{DownloadCtx, DownloadError, DownloadOutcome, Downloader};
use rd_core::{Chunk, DownloadState, FileExistsPolicy, HttpState, Transfer};
use rd_net::RateLimiter;
use rd_net::reqwest::header::{ETAG, HeaderName, LAST_MODIFIED};
use rd_net::reqwest::{Client, Response, StatusCode};
use rd_net::transfer::{
    Backoff, RetryPolicy, content_range, place_file, send_get, without_credentials,
};
use tokio::fs;
use url::Url;

use job::Job;
use table::ChunkTable;

/// Files up to this size are fetched over one connection (R16).
const MIN_CHUNKED_SIZE: u64 = 1024 * 1024;
const MAX_CONNECTIONS: u32 = 16;

/// Chunked HTTP(S) download into `ctx.part_path` (which must end in `.part`), renamed when complete.
pub struct HttpDownloader {
    client: Client,
    connections: usize,
    file_exists: FileExistsPolicy,
    retry: RetryPolicy,
    limiter: Arc<RateLimiter>,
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
            limiter: Arc::new(RateLimiter::new(0)),
        }
    }

    /// Shares the global speed limit (R18); without it the download is unlimited.
    pub fn with_rate_limiter(mut self, limiter: Arc<RateLimiter>) -> Self {
        self.limiter = limiter;
        self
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
            limiter: Arc::clone(&self.limiter),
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
        check_size(ctx.expected_size, probe.size)?;
        let connections = if probe.ranged { self.connections } else { 1 };
        let (job, first) = self.prepare(url, probe, ctx).await?;
        Arc::new(job).run(connections, first).await?;
        // A body of unknown size is checked once it has ended.
        check_size(
            ctx.expected_size,
            Some(ctx.downloaded.load(Ordering::Relaxed)),
        )?;
        // On disk before the store can say Finished: a power loss must not leave holes in the file.
        fs::File::open(&ctx.part_path).await?.sync_all().await?;
        let path = place_file(self.file_exists, &ctx.part_path, &target).await?;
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

/// A server may answer with another file than the link check saw (an error page with status 200).
fn check_size(expected: Option<u64>, got: Option<u64>) -> Result<(), DownloadError> {
    match (expected, got) {
        (Some(expected), Some(got)) if expected != got => {
            Err(DownloadError::SizeChanged { expected, got })
        }
        _ => Ok(()),
    }
}

fn wrong_range() -> DownloadError {
    DownloadError::Network("server sent another byte range or file than requested".to_owned())
}

/// Creates (or replaces) the part file after checking the free disk space, and preallocates it
/// when chunks are written at their offsets.
async fn create_part(path: &Path, size: Option<u64>, preallocate: bool) -> io::Result<()> {
    // A new inode: a late write of a dropped earlier job lands in the old, unlinked one.
    match fs::remove_file(path).await {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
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

/// A poisoned lock is used as is: writers only assign plain values, so the data stays consistent.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
