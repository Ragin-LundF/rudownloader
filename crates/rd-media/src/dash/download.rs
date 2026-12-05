use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use rd_core::plugin::{DownloadCtx, DownloadError, DownloadOutcome, Downloader};
use rd_core::{FileExistsPolicy, Transfer};
use rd_net::reqwest::StatusCode;
use rd_net::transfer::{Backoff, Failure, RetryPolicy, content_range, send_get};
use rd_net::{Client, RateLimiter};
use url::Url;

use super::plan::{Track, track};
use super::{parse, period, select};
use crate::segments::{Resource, ScopedHeaders, Segment, SegmentDownloader, stream_error};

/// Byte-range size a single-file representation is split into, so it resumes in parts.
const FILE_PART_BYTES: u64 = 8 * 1024 * 1024;

/// Downloads a static DASH presentation: the chosen (else the best) video and audio
/// representations' segments in parallel, resumable per segment, each track joined (init section
/// first) and both muxed to mp4 with ffmpeg.
pub struct DashDownloader {
    inner: SegmentDownloader,
}

impl DashDownloader {
    /// `ffmpeg_path` is the path from the settings; `None` looks for ffmpeg on `PATH`.
    pub fn new(
        client: Client,
        file_exists: FileExistsPolicy,
        retry: RetryPolicy,
        ffmpeg_path: Option<PathBuf>,
    ) -> Self {
        Self {
            inner: SegmentDownloader {
                client,
                file_exists,
                retry,
                ffmpeg_path,
                limiter: Arc::new(RateLimiter::new(0)),
            },
        }
    }

    /// Shares the global speed limit (R18); without it the download is unlimited.
    pub fn with_rate_limiter(mut self, limiter: Arc<RateLimiter>) -> Self {
        self.inner.limiter = limiter;
        self
    }

    /// Byte-range parts of a single file; one whole-file part if the server ignores ranges.
    async fn file_parts(
        &self,
        url: Url,
        headers: &ScopedHeaders,
    ) -> Result<Vec<Segment>, DownloadError> {
        let size = self.size(&url, &headers.for_url(&url)).await?;
        let segment = |range| Segment {
            resource: Resource {
                url: url.clone(),
                range,
                total: size,
            },
            key: None,
            init: None,
        };
        let Some(size) = size else {
            return Ok(vec![segment(None)]);
        };
        Ok((0..size)
            .step_by(FILE_PART_BYTES as usize)
            .map(|first| segment(Some((first, (first + FILE_PART_BYTES).min(size) - 1))))
            .collect())
    }

    /// The full size from a one-byte range request, `None` without range support.
    async fn size(
        &self,
        url: &Url,
        headers: &[(String, String)],
    ) -> Result<Option<u64>, DownloadError> {
        let mut backoff = Backoff::new(self.inner.retry);
        loop {
            let result: Result<_, Failure> =
                send_get(&self.inner.client, url, headers, Some((0, Some(0))), None)
                    .await
                    .map(|response| {
                        (response.status() == StatusCode::PARTIAL_CONTENT)
                            .then(|| content_range(&response))
                            .flatten()
                            .map(|(_, total)| total)
                    });
            match result {
                Ok(size) => return Ok(size),
                Err(failure) => backoff.wait(failure).await?,
            }
        }
    }
}

#[async_trait]
impl Downloader for DashDownloader {
    fn protocol(&self) -> &'static str {
        "dash"
    }

    fn cleanup(&self, part_path: &Path) {
        SegmentDownloader::cleanup(part_path);
    }

    async fn download(
        &self,
        transfer: &Transfer,
        ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError> {
        let Transfer::Dash { mpd, video, audio } = transfer else {
            return Err(DownloadError::Unsupported(transfer.protocol().to_owned()));
        };
        let target = SegmentDownloader::target(ctx)?;
        if self.inner.skips(&target).await? {
            return Ok(DownloadOutcome::Skipped { path: target });
        }
        let headers = ScopedHeaders::new(ctx, mpd);
        let (base, body) = self.inner.manifest(mpd, &headers.for_url(mpd)).await?;
        let manifest = parse(&body)?;
        if manifest.mpdtype.as_deref() == Some("dynamic") {
            return Err(stream_error("live streams not supported yet"));
        }
        let period = period(&manifest)?;
        let mut tracks = Vec::new();
        for stream in select(period, video.as_deref(), audio.as_deref())? {
            tracks.push(match track(&manifest, &base, period, &stream)? {
                Track::Segments(segments) => segments,
                Track::File(url) => self.file_parts(url, &headers).await?,
            });
        }
        self.inner.run(ctx, &target, headers, tracks).await
    }
}
