use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rd_core::plugin::DownloadError;
use rd_core::{DownloadState, HttpState};
use rd_net::RateLimiter;
use rd_net::reqwest::{Client, Response, StatusCode};
use tokio::fs::OpenOptions;
use tokio::task::{JoinSet, spawn_blocking};
use url::Url;

use super::table::ChunkTable;
use super::{lock, wrong_range};
use rd_net::transfer::{Backoff, Failure, RetryPolicy, content_range, send_get};

/// Bytes collected per connection before they are written (NFR: ≥ 1 MiB).
const BUFFER_SIZE: usize = 1024 * 1024;

/// One running download: its connections share the chunk table and write into the part file.
pub(super) struct Job {
    pub client: Client,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    /// The server answers range requests and the size is known; only then is the state resumable.
    pub ranged: bool,
    pub part_path: PathBuf,
    pub retry: RetryPolicy,
    pub table: Mutex<ChunkTable>,
    /// Size and validators published with every state update.
    pub meta: HttpState,
    pub state: Arc<Mutex<Option<DownloadState>>>,
    pub downloaded: Arc<AtomicU64>,
    pub limiter: Arc<RateLimiter>,
}

impl Job {
    /// Runs up to `connections` workers; `first` is the probe response, reused for chunk 0.
    /// Dropping the future aborts all workers (pause/stop).
    pub async fn run(
        self: Arc<Self>,
        connections: usize,
        mut first: Option<Response>,
    ) -> Result<(), DownloadError> {
        let mut workers = JoinSet::new();
        for _ in 0..connections {
            let Some(i) = self.table().next_chunk() else {
                break;
            };
            let response = if i == 0 { first.take() } else { None };
            workers.spawn(Arc::clone(&self).work(i, response));
        }
        while let Some(joined) = workers.join_next().await {
            joined.map_err(io::Error::other)??;
        }
        Ok(())
    }

    async fn work(
        self: Arc<Self>,
        mut i: usize,
        mut first: Option<Response>,
    ) -> Result<(), DownloadError> {
        // A plain std file written on a blocking thread: `tokio::fs::File` would copy every buffer
        // into its own (memory NFR, T17).
        let file = OpenOptions::new().write(true).open(&self.part_path).await?;
        let file = Arc::new(file.into_std().await);
        let mut buf = Vec::with_capacity(BUFFER_SIZE);
        loop {
            self.fetch_chunk(i, &file, &mut buf, first.take()).await?;
            match self.table().next_chunk() {
                Some(next) => i = next,
                None => return Ok(()),
            }
        }
    }

    async fn fetch_chunk(
        &self,
        i: usize,
        file: &Arc<File>,
        buf: &mut Vec<u8>,
        mut response: Option<Response>,
    ) -> Result<(), DownloadError> {
        let mut backoff = Backoff::new(self.retry);
        while !self.table().is_complete(i) {
            let before = self.table().next_byte(i);
            let outcome = match response.take() {
                Some(response) => self.stream(i, response, buf, file).await,
                None => match self.request(i).await {
                    Ok(response) => self.stream(i, response, buf, file).await,
                    Err(failure) => Err(failure),
                },
            };
            let Err(failure) = outcome else {
                continue;
            };
            if self.table().next_byte(i) > before {
                backoff.reset();
            }
            backoff.wait(failure).await?;
            if !self.ranged {
                self.restart(i, buf, file).await?;
            }
        }
        Ok(())
    }

    async fn request(&self, i: usize) -> Result<Response, Failure> {
        if !self.ranged {
            return send_get(&self.client, &self.url, &self.headers, None, None).await;
        }
        let (from, to) = {
            let table = self.table();
            (table.next_byte(i), table.end(i) - 1)
        };
        // A weak ETag is not allowed in If-Range.
        let if_range = (self.meta.etag.as_deref())
            .filter(|etag| !etag.starts_with("W/"))
            .or(self.meta.last_modified.as_deref());
        let response = send_get(
            &self.client,
            &self.url,
            &self.headers,
            Some((from, Some(to))),
            if_range,
        )
        .await?;
        // A 200 here means the file changed (If-Range) or ranges are ignored now.
        let expected = self.meta.size.map(|size| (from, size));
        if response.status() != StatusCode::PARTIAL_CONTENT || content_range(&response) != expected
        {
            return Err(Failure::Fatal(wrong_range()));
        }
        Ok(response)
    }

    /// Reads `response` into chunk `i` until the chunk is complete; any end short of that is a failure,
    /// except for a download of unknown size.
    async fn stream(
        &self,
        i: usize,
        mut response: Response,
        buf: &mut Vec<u8>,
        file: &Arc<File>,
    ) -> Result<(), Failure> {
        while let Some(bytes) = response.chunk().await? {
            let (taken, complete) = {
                let mut table = self.table();
                let taken = table.accept(i, bytes.len());
                (taken, table.is_complete(i))
            };
            // Only bytes the chunk takes count; the rest of a response cut off at the chunk end is dropped.
            self.limiter.acquire(taken).await;
            // The last piece before a flush overflows the 1 MiB; grow by just that piece instead of
            // doubling to 2 MiB per connection (memory NFR, T17).
            buf.reserve_exact(taken);
            buf.extend_from_slice(&bytes[..taken]);
            if complete || buf.len() >= BUFFER_SIZE {
                self.flush(i, buf, file).await?;
            }
            if complete {
                return Ok(());
            }
        }
        if self.meta.size.is_some() {
            return Err(Failure::Transient("connection closed early".to_owned()));
        }
        self.table().close(i);
        self.flush(i, buf, file).await?;
        Ok(())
    }

    /// Writes the buffer to the part file, then records it in the table and the shared state.
    /// No fsync per buffer: the state is safe against an app crash, not against a power loss.
    async fn flush(&self, i: usize, buf: &mut Vec<u8>, file: &Arc<File>) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let offset = self.table().write_offset(i);
        // The buffer moves to the blocking thread and back, so it is never copied. Dropped (pause),
        // the write still completes, but the table and state never claim it.
        let (data, file) = (std::mem::take(buf), Arc::clone(file));
        let (data, written) = spawn_blocking(move || {
            let written = file.write_all_at(&data, offset);
            (data, written)
        })
        .await
        .map_err(io::Error::other)?;
        *buf = data;
        written?;
        let len = buf.len() as u64;
        buf.clear();
        let mut table = self.table();
        table.mark_written(i, len);
        self.downloaded.fetch_add(len, Ordering::Relaxed);
        if self.ranged {
            *lock(&self.state) = Some(DownloadState::Http(HttpState {
                chunks: table.chunks().to_vec(),
                ..self.meta.clone()
            }));
        }
        Ok(())
    }

    /// Without ranges a failed transfer can only start over from byte zero.
    async fn restart(&self, i: usize, buf: &mut Vec<u8>, file: &Arc<File>) -> io::Result<()> {
        buf.clear();
        let file = Arc::clone(file);
        spawn_blocking(move || file.set_len(0))
            .await
            .map_err(io::Error::other)??;
        self.table().restart(i);
        self.downloaded.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn table(&self) -> MutexGuard<'_, ChunkTable> {
        lock(&self.table)
    }
}
