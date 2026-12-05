//! yt-dlp backend (02 B8): discovery, resolve with `-J`, delegated download, managed install and update.

mod cookies;
mod downloader;
mod extractor;
mod formats;
mod managed;
mod tool;

pub use cookies::{AccountUse, CookieProblem, CookieSource, InvalidProfile};
pub use downloader::YtDlpDownloader;
pub use extractor::YtDlpExtractor;
pub use managed::{InstallError, Releases, is_newer};
pub use tool::{YtDlp, YtDlpError, deno_version};
