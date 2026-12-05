//! yt-dlp backend (02 B8): discovery, resolve with `-J`, delegated download, managed install and update.

mod check;
mod cookies;
mod downloader;
mod extractor;
mod formats;
mod managed;
mod tool;

pub use check::{
    CHECK_TIMEOUT, CheckProblem, FULL_DISK_ACCESS_SETTINGS, browser_installed, check_account,
    uses_keychain,
};
pub use cookies::{
    AccountCallback, AccountUse, CookieProblem, CookieSource, InvalidBrowser, create_private_dir,
};
pub use downloader::YtDlpDownloader;
pub use extractor::YtDlpExtractor;
pub use managed::{InstallError, Releases, is_newer};
pub use tool::{YtDlp, YtDlpError, deno_version};
