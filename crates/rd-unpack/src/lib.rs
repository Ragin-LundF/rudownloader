//! Archive extraction after downloads (R24–R26): zip, 7z and RAR, single or multi-part, with passwords.

mod detect;
mod error;
mod extract;
mod format;
mod post_processor;
mod safe_path;

pub use detect::{ArchiveKind, ArchiveSet, find_archives};
pub use error::UnpackError;
pub use extract::{ExtractOptions, extract};
pub use post_processor::{ExtractPostProcessor, PasswordSource};
