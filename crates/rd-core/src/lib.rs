//! Domain types and extension traits shared by all RuDownloader crates.

mod account;
pub mod file_name;
mod media;
mod package;
pub mod plugin;
mod settings;
mod state;

pub use account::{Account, AccountId, AccountSource, Browser, SITES, Site};
pub use media::{MediaItem, Resolved, Transfer, Variant};
pub use package::{Link, LinkId, LinkStatus, Package, PackageId, PackageList};
pub use settings::{FileExistsPolicy, FinishedCleanup, Language, Settings, Theme, VideoQuality};
pub use state::{Chunk, DownloadState, HttpState, SegmentBitmap, SegmentState};
