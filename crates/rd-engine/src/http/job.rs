use std::io::SeekFrom;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rd_core::plugin::DownloadError;
use rd_core::{DownloadState, HttpState};
use rd_net::reqwest::{Client, Response, StatusCode};
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::task::JoinSet;
use url::Url;

use super::retry::{Backoff, Failure, RetryPolicy};
use super::table::ChunkTable;
use super::{content_range, lock, send_get, wrong_range};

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
            joined.map_err(std::io::Error::other)??;
        }
        Ok(())
    }

    async fn work(
        self: Arc<Self>,
        mut i: usize,
        mut first: Option<Response>,
    ) -> Result<(), DownloadError> {
        let mut file = OpenOptions::new().write(true).open(&self.part_path).await?;
        loop {
            self.fetch_chunk(i, &mut file, first.take()).await?;
            match self.table().next_chunk() {
                Some(next) => i = next,
                None => return Ok(()),
            }
        }
    }

    async fn fetch_chunk(
        &self,
        i: usize,
        file: &mut File,
        mut response: Option<Response>,
    ) -> Result<(), DownloadError> {
        let mut buf = Vec::with_capacity(BUFFER_SIZE);
        let mut backoff = Backoff::new(self.retry);
        while !self.table().is_complete(i) {
            let before = self.table().next_byte(i);
            let outcome = match response.take() {
                Some(response) => self.stream(i, response, &mut buf, file).await,
                None => match self.request(i).await {
                    Ok(response) => self.stream(i, response, &mut buf, file).await,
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
                self.restart(i, &mut buf, file).await?;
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
        file: &mut File,
    ) -> Result<(), Failure> {
        while let Some(bytes) = response.chunk().await? {
            let (taken, complete) = {
                let mut table = self.table();
                let taken = table.accept(i, bytes.len());
                (taken, table.is_complete(i))
            };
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
    async fn flush(&self, i: usize, buf: &mut Vec<u8>, file: &mut File) -> std::io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let offset = self.table().write_offset(i);
        file.seek(SeekFrom::Start(offset)).await?;
        file.write_all(buf).await?;
        file.flush().await?;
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
    async fn restart(&self, i: usize, buf: &mut Vec<u8>, file: &mut File) -> std::io::Result<()> {
        buf.clear();
        file.set_len(0).await?;
        self.table().restart(i);
        self.downloaded.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn table(&self) -> MutexGuard<'_, ChunkTable> {
        lock(&self.table)
    }
}
