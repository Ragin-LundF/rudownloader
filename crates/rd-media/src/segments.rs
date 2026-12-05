//! The segment pipeline shared by HLS and DASH: parallel fetch with retries and the speed limit,
//! per-segment resume, joining per track and the ffmpeg remux.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt, KeyIvInit};
use futures_util::TryStreamExt as _;
use rd_core::plugin::{DownloadCtx, DownloadError, DownloadOutcome, ExtractError};
use rd_core::{DownloadState, FileExistsPolicy, SegmentBitmap, SegmentState};
use rd_net::reqwest::{Response, StatusCode};
use rd_net::transfer::{
    Backoff, Failure, RetryPolicy, content_range, place_file, send_get, without_credentials,
};
use rd_net::{Client, RateLimiter};
use tokio::fs::{self, File};
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::Ffmpeg;

/// Long VOD playlists and MPDs reach a few MiB; anything far beyond is not a manifest.
pub(crate) const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;
/// Segments fetched at the same time (02 B6).
const PARALLEL_SEGMENTS: usize = 4;
/// Segments are held in memory until written; real ones are a few MiB.
const MAX_SEGMENT_BYTES: usize = 256 * 1024 * 1024;

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

/// One segment to fetch, with everything inherited from earlier tags resolved.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Segment {
    pub resource: Resource,
    pub key: Option<AesKey>,
    /// The init section, set on the first segment that uses it; it is written in front of that
    /// segment's data.
    pub init: Option<Resource>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Resource {
    pub url: Url,
    /// Inclusive byte range `(first, last)`.
    pub range: Option<(u64, u64)>,
    /// Size of the whole file the range is cut from, if known: a server reporting another size
    /// serves a changed file.
    pub total: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AesKey {
    pub uri: Url,
    pub iv: [u8; 16],
}

/// Downloads planned segments in parallel into `<name>.segments/` beside the part file (resumable per
/// segment), joins them into `ctx.part_path` (a second, audio track into `<name>.audio`) and remuxes
/// to mp4 with ffmpeg.
pub(crate) struct SegmentDownloader {
    pub client: Client,
    pub file_exists: FileExistsPolicy,
    pub retry: RetryPolicy,
    pub ffmpeg_path: Option<PathBuf>,
    pub limiter: Arc<RateLimiter>,
}

impl SegmentDownloader {
    /// [`rd_core::plugin::Downloader::cleanup`] for segment downloads: the part file, the segment
    /// folder and the audio and remux side files.
    pub fn cleanup(part_path: &Path) {
        let _ = std::fs::remove_file(part_path);
        let _ = std::fs::remove_dir_all(part_path.with_extension("segments"));
        for side_file in ["audio", "remux"] {
            let _ = std::fs::remove_file(part_path.with_extension(side_file));
        }
    }

    /// The final path of the download: the part path without `.part`.
    pub fn target(ctx: &DownloadCtx) -> Result<PathBuf, DownloadError> {
        if ctx.part_path.extension() != Some(OsStr::new("part")) {
            return Err(DownloadError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("part file must end in .part: {}", ctx.part_path.display()),
            )));
        }
        Ok(ctx.part_path.with_extension(""))
    }

    /// Whether the policy skips an existing `target`.
    pub async fn skips(&self, target: &Path) -> Result<bool, DownloadError> {
        Ok(self.file_exists == FileExistsPolicy::Skip && fs::try_exists(target).await?)
    }

    /// A manifest with its final URL (the base for relative URIs), with retries and the speed limit.
    pub async fn manifest(
        &self,
        url: &Url,
        headers: &[(String, String)],
    ) -> Result<(Url, Vec<u8>), DownloadError> {
        let mut backoff = Backoff::new(self.retry);
        loop {
            match fetch_manifest(&self.client, url, headers, Some(&self.limiter)).await {
                Ok(fetched) => return Ok(fetched),
                Err(failure) => backoff.wait(failure).await?,
            }
        }
    }

    /// Downloads `tracks` (the video or only track, then an optional audio track) into `target`.
    pub async fn run(
        &self,
        ctx: &DownloadCtx,
        target: &Path,
        headers: ScopedHeaders,
        tracks: Vec<Vec<Segment>>,
    ) -> Result<DownloadOutcome, DownloadError> {
        let mut tracks = tracks.into_iter();
        let mut segments = tracks.next().unwrap_or_default();
        let audio_from = segments.len();
        segments.extend(tracks.flatten());
        let job = Job {
            audio_from,
            segments,
            dir: ctx.part_path.with_extension("segments"),
            headers,
        };
        let done = resume(ctx, &job).await?;
        let pending: Vec<usize> = (0..job.segments.len())
            .filter(|&i| !done.is_set(i))
            .collect();
        let keys = self.keys(&job, &pending).await?;
        futures_util::stream::iter(pending.into_iter().map(Ok))
            .map_ok(|i| self.fetch_segment(&job, &keys, i, ctx))
            .try_buffer_unordered(PARALLEL_SEGMENTS)
            .try_collect::<()>()
            .await?;
        // Looked up only now: without ffmpeg the segments stay, and a retry after installing it
        // only joins and remuxes.
        let ffmpeg = Ffmpeg::locate(self.ffmpeg_path.as_deref())?;
        job.join_into(&ctx.part_path, 0..job.audio_from).await?;
        let audio = ctx.part_path.with_extension("audio");
        let has_audio = job.audio_from < job.segments.len();
        if has_audio {
            job.join_into(&audio, job.audio_from..job.segments.len())
                .await?;
        }
        let remuxed = ctx.part_path.with_extension("remux");
        ffmpeg
            .remux_to_mp4(
                &ctx.part_path,
                has_audio.then_some(audio.as_path()),
                &remuxed,
            )
            .await?;
        let path = place_file(self.file_exists, &remuxed, target).await?;
        fs::remove_file(&ctx.part_path).await?;
        if has_audio {
            fs::remove_file(&audio).await?;
        }
        fs::remove_dir_all(&job.dir).await?;
        Ok(DownloadOutcome::Completed { path })
    }

    /// GET with retries; a byte range must come back as exactly that range.
    async fn fetch(
        &self,
        resource: &Resource,
        headers: &[(String, String)],
    ) -> Result<Vec<u8>, DownloadError> {
        let mut backoff = Backoff::new(self.retry);
        loop {
            match self.try_fetch(resource, headers).await {
                Ok(body) => return Ok(body),
                Err(failure) => backoff.wait(failure).await?,
            }
        }
    }

    async fn try_fetch(
        &self,
        resource: &Resource,
        headers: &[(String, String)],
    ) -> Result<Vec<u8>, Failure> {
        let range = resource.range.map(|(first, last)| (first, Some(last)));
        let response = send_get(&self.client, &resource.url, headers, range, None).await?;
        if let Some((first, last)) = resource.range {
            let served = (response.status() == StatusCode::PARTIAL_CONTENT)
                .then(|| content_range(&response))
                .flatten();
            let expected_total = |total| resource.total.is_none_or(|expected| expected == total);
            if !served.is_some_and(|(start, total)| {
                start == first && total > last && expected_total(total)
            }) {
                return Err(Failure::Fatal(DownloadError::Network(
                    "server sent another byte range of a segment than requested, or the file changed"
                        .to_owned(),
                )));
            }
        }
        let body = read_capped(response, MAX_SEGMENT_BYTES, Some(&self.limiter)).await?;
        let expected = resource.range.map(|(first, last)| last - first + 1);
        if expected.is_some_and(|expected| expected != body.len() as u64) {
            return Err(Failure::Transient("segment ended early".to_owned()));
        }
        Ok(body)
    }

    /// Fetches each AES-128 key the pending segments need, once.
    async fn keys(
        &self,
        job: &Job,
        pending: &[usize],
    ) -> Result<HashMap<Url, [u8; 16]>, DownloadError> {
        let mut keys = HashMap::new();
        for key in pending.iter().filter_map(|&i| job.segments[i].key.as_ref()) {
            if keys.contains_key(&key.uri) {
                continue;
            }
            let resource = Resource {
                url: key.uri.clone(),
                range: None,
                total: None,
            };
            let bytes = self
                .fetch(&resource, &job.headers.for_url(&key.uri))
                .await?;
            let key_bytes: [u8; 16] = bytes
                .try_into()
                .map_err(|_| stream_error("AES-128 key is not 16 bytes long"))?;
            keys.insert(key.uri.clone(), key_bytes);
        }
        Ok(keys)
    }

    /// Fetches, decrypts and writes segment `i`, then marks it done in the shared state.
    async fn fetch_segment(
        &self,
        job: &Job,
        keys: &HashMap<Url, [u8; 16]>,
        i: usize,
        ctx: &DownloadCtx,
    ) -> Result<(), DownloadError> {
        let segment: &Segment = &job.segments[i];
        // shortcut: an init section is never decrypted (encrypted EXT-X-MAP is rare); add when a stream needs it.
        let mut data = match &segment.init {
            Some(init) => self.fetch(init, &job.headers.for_url(&init.url)).await?,
            None => Vec::new(),
        };
        let resource = &segment.resource;
        let mut body = self
            .fetch(resource, &job.headers.for_url(&resource.url))
            .await?;
        if let Some(key) = &segment.key {
            let key_bytes = keys
                .get(&key.uri)
                .ok_or_else(|| stream_error("AES-128 key missing"))?;
            let plain_len = Aes128CbcDec::new(key_bytes.into(), (&key.iv).into())
                .decrypt_padded::<Pkcs7>(&mut body)
                .map_err(|_| stream_error("AES-128 segment does not decrypt"))?
                .len();
            body.truncate(plain_len);
        }
        data.append(&mut body);
        // Written under a temporary name and synced first, so a crash never leaves a short file
        // under the final name.
        let path = job.segment_path(i);
        let temporary = path.with_extension("seg.tmp");
        let mut file = File::create(&temporary).await?;
        file.write_all(&data).await?;
        file.sync_all().await?;
        drop(file);
        fs::rename(&temporary, &path).await?;
        ctx.downloaded
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        if let Some(DownloadState::Segments(state)) = &mut *lock(&ctx.state) {
            state.done.set(i);
        }
        Ok(())
    }
}

struct Job {
    /// All tracks' segments: the video (or only) track, then the audio track from `audio_from` on.
    segments: Vec<Segment>,
    /// `segments.len()` without a separate audio track.
    audio_from: usize,
    /// One file per finished segment.
    dir: PathBuf,
    headers: ScopedHeaders,
}

impl Job {
    fn segment_path(&self, i: usize) -> PathBuf {
        self.dir.join(format!("{i:06}.seg"))
    }

    /// The segments' resources, one per line, without query strings: they often carry expiring
    /// tokens, which must neither stop a resume nor be written to disk.
    fn plan(&self) -> String {
        let mut plan = String::new();
        for segment in &self.segments {
            let mut url = segment.resource.url.clone();
            url.set_query(None);
            plan.push_str(&format!("{url} {:?}\n", segment.resource.range));
        }
        plan
    }

    /// Writes the segment files `range` in order into `out`; ts and fMP4 fragments concatenate as is.
    async fn join_into(&self, out: &Path, range: Range<usize>) -> io::Result<()> {
        let mut out = File::create(out).await?;
        for i in range {
            let mut segment = File::open(self.segment_path(i)).await?;
            tokio::io::copy(&mut segment, &mut out).await?;
        }
        out.flush().await
    }
}

/// The item's headers; credentials go only to the manifest's origin.
pub(crate) struct ScopedHeaders {
    headers: Vec<(String, String)>,
    origin: url::Origin,
}

impl ScopedHeaders {
    pub fn new(ctx: &DownloadCtx, manifest: &Url) -> Self {
        Self {
            headers: ctx.headers.clone(),
            origin: manifest.origin(),
        }
    }

    pub fn for_url(&self, url: &Url) -> Vec<(String, String)> {
        if url.origin() == self.origin {
            self.headers.clone()
        } else {
            without_credentials(&self.headers)
        }
    }
}

/// Keeps the stored done-bits whose segment file still exists and publishes the result as the
/// current state. The segment directory keeps the plan it was made for: another plan (a changed
/// manifest or variant) empties it and starts over.
async fn resume(ctx: &DownloadCtx, job: &Job) -> io::Result<SegmentBitmap> {
    let count = job.segments.len();
    let plan = job.plan();
    let plan_path = job.dir.join("plan");
    let same_plan = fs::read_to_string(&plan_path)
        .await
        .is_ok_and(|stored| stored == plan);
    if !same_plan {
        // A missing directory is fine; anything left in it is overwritten anyway.
        let _ = fs::remove_dir_all(&job.dir).await;
        fs::create_dir_all(&job.dir).await?;
        fs::write(&plan_path, &plan).await?;
    }
    let stored = match &*lock(&ctx.state) {
        Some(DownloadState::Segments(state)) if same_plan && state.done.len() == count => {
            Some(state.done.clone())
        }
        _ => None,
    };
    let mut done = SegmentBitmap::new(count);
    let mut bytes = 0;
    if let Some(stored) = stored {
        for i in (0..count).filter(|&i| stored.is_set(i)) {
            if let Ok(meta) = fs::metadata(job.segment_path(i)).await {
                done.set(i);
                bytes += meta.len();
            }
        }
    }
    ctx.downloaded.store(bytes, Ordering::Relaxed);
    *lock(&ctx.state) = Some(DownloadState::Segments(SegmentState { done: done.clone() }));
    Ok(done)
}

/// Fetches a manifest once; returns its body with its final URL, the base for relative URIs.
pub(crate) async fn fetch_manifest(
    client: &Client,
    url: &Url,
    headers: &[(String, String)],
    limiter: Option<&RateLimiter>,
) -> Result<(Url, Vec<u8>), Failure> {
    let response = send_get(client, url, headers, None, None).await?;
    let base = response.url().clone();
    let body = read_capped(response, MAX_MANIFEST_BYTES, limiter).await?;
    Ok((base, body))
}

/// Reads the whole body, at most `cap` bytes, through the speed limit if one is given.
async fn read_capped(
    mut response: Response,
    cap: usize,
    limiter: Option<&RateLimiter>,
) -> Result<Vec<u8>, Failure> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if let Some(limiter) = limiter {
            limiter.acquire(chunk.len()).await;
        }
        if body.len() + chunk.len() > cap {
            return Err(Failure::Fatal(stream_error(&format!(
                "response larger than {cap} bytes"
            ))));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(crate) fn to_extract_error(error: DownloadError) -> ExtractError {
    match error {
        DownloadError::Drm { scheme } => ExtractError::Drm { scheme },
        DownloadError::Stream(message) => ExtractError::Parse(message),
        DownloadError::LocalAddress => ExtractError::LocalAddress,
        error => ExtractError::Network(error.to_string()),
    }
}

pub(crate) fn extract_error(failure: Failure) -> ExtractError {
    match failure {
        Failure::Transient(message) => ExtractError::Network(message),
        Failure::Fatal(error) => to_extract_error(error),
    }
}

pub(crate) fn join(base: &Url, uri: &str) -> Result<Url, DownloadError> {
    base.join(uri)
        .map_err(|error| stream_error(&format!("invalid URI {uri}: {error}")))
}

pub(crate) fn stream_error(message: &str) -> DownloadError {
    DownloadError::Stream(message.to_owned())
}

/// A poisoned lock is used as is: writers only set bits or assign plain values.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
