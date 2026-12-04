//! Domain types and extension traits shared by all RuDownloader crates.

mod media;
mod package;
pub mod plugin;
mod settings;
mod state;

pub use media::{MediaItem, Resolved, Transfer, Variant};
pub use package::{Link, LinkId, LinkStatus, Package, PackageId, PackageList};
pub use settings::{FileExistsPolicy, Language, Settings, Theme, VideoQuality};
pub use state::{Chunk, DownloadState, HttpState, SegmentBitmap, SegmentState};
