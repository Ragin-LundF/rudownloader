//! Segmented media (02 B6–B7): HLS playlists, DASH manifests, DRM detection, segment download and the
//! ffmpeg runner.

pub mod dash;
mod ffmpeg;
pub mod hls;
mod segments;

pub use dash::DashDownloader;
pub use ffmpeg::Ffmpeg;
pub use hls::HlsDownloader;
