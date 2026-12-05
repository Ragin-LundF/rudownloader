use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{DownloadState, MediaItem};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PackageId(pub i64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LinkId(pub i64);

/// Which page a package is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageList {
    AddLinks,
    Downloads,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub id: PackageId,
    pub name: String,
    pub folder: PathBuf,
    pub list: PackageList,
    /// The folder inside the download folder the user chose (R13); `None` = automatic: the package's
    /// name, or the download folder itself for a single file (UI-Q6).
    pub subfolder: Option<PathBuf>,
    pub links: Vec<Link>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub id: LinkId,
    pub item: MediaItem,
    pub status: LinkStatus,
    /// Where the download writes; `None` until the engine picks it.
    pub part_path: Option<PathBuf>,
    /// The finished file; differs from the part path's name when the file-exists policy renamed it.
    pub final_path: Option<PathBuf>,
    /// Resume data; `None` until the download starts.
    pub state: Option<DownloadState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum LinkStatus {
    Online,
    Offline,
    Drm,
    Queued,
    Paused,
    Running,
    Finished,
    Failed {
        reason: String,
    },
    /// A status stored by a newer version.
    #[serde(other)]
    Unknown,
}
