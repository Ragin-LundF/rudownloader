use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use m3u8_rs::{MediaPlaylist, Playlist};
use rd_core::plugin::{DownloadCtx, DownloadError, DownloadOutcome, Downloader};
use rd_core::{FileExistsPolicy, Transfer};
use rd_net::transfer::RetryPolicy;
use rd_net::{Client, RateLimiter};
use url::Url;

use super::plan::segments;
use super::{audio_rendition, best_first, parse_playlist};
use crate::segments::{ScopedHeaders, SegmentDownloader, stream_error};

/// Downloads an HLS stream: segments in parallel into `<name>.segments/` beside the part file
/// (resumable per segment), then joined into `ctx.part_path` (a separate audio rendition into
/// `<name>.audio`) and remuxed to mp4 with ffmpeg.
pub struct HlsDownloader {
    inner: SegmentDownloader,
}

impl HlsDownloader {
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

    /// The media playlists to download: the chosen variant (the best one for an empty id), then its
    /// separate audio rendition if it has one. Each comes with its URL, the base for its segments.
    async fn tracks(
        &self,
        url: &Url,
        variant_id: &str,
        headers: &ScopedHeaders,
    ) -> Result<Vec<(Url, MediaPlaylist)>, DownloadError> {
        let (base, playlist) = self.playlist(url, headers).await?;
        let master = match playlist {
            Playlist::MediaPlaylist(media) => return Ok(vec![(base, media)]),
            Playlist::MasterPlaylist(master) => master,
        };
        let streams = best_first(&master.variants);
        let stream = if variant_id.is_empty() {
            streams.first()
        } else {
            streams.iter().find(|stream| stream.uri == variant_id)
        }
        .ok_or_else(|| stream_error("variant not found in the master playlist"))?;
        let audio_uri = audio_rendition(&master, stream).and_then(|media| media.uri.as_deref());
        let mut tracks = Vec::new();
        for uri in std::iter::once(stream.uri.as_str()).chain(audio_uri) {
            let media_url = base
                .join(uri)
                .map_err(|error| stream_error(&error.to_string()))?;
            match self.playlist(&media_url, headers).await? {
                (base, Playlist::MediaPlaylist(media)) => tracks.push((base, media)),
                (_, Playlist::MasterPlaylist(_)) => {
                    return Err(stream_error("variant is a master playlist"));
                }
            }
        }
        Ok(tracks)
    }

    async fn playlist(
        &self,
        url: &Url,
        headers: &ScopedHeaders,
    ) -> Result<(Url, Playlist), DownloadError> {
        let (base, body) = self.inner.manifest(url, &headers.for_url(url)).await?;
        Ok((base, parse_playlist(&body)?))
    }
}

#[async_trait]
impl Downloader for HlsDownloader {
    fn protocol(&self) -> &'static str {
        "hls"
    }

    fn cleanup(&self, part_path: &Path) {
        SegmentDownloader::cleanup(part_path);
    }

    async fn download(
        &self,
        transfer: &Transfer,
        ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError> {
        let Transfer::Hls {
            master_or_media,
            variant_id,
        } = transfer
        else {
            return Err(DownloadError::Unsupported(transfer.protocol().to_owned()));
        };
        let target = SegmentDownloader::target(ctx)?;
        if self.inner.skips(&target).await? {
            return Ok(DownloadOutcome::Skipped { path: target });
        }
        let headers = ScopedHeaders::new(ctx, master_or_media);
        let mut tracks = Vec::new();
        for (base, media) in self.tracks(master_or_media, variant_id, &headers).await? {
            tracks.push(segments(&base, &media)?);
        }
        self.inner.run(ctx, &target, headers, tracks).await
    }
}
