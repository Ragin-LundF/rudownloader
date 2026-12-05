use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use rd_core::{AccountId, Browser, LinkId, PackageId, Settings};
use tokio::sync::broadcast;
use url::Url;

/// What the UI (or a CLI) asks the core to do. Unknown ids are ignored.
#[derive(Debug, Clone)]
pub enum Command {
    /// Finds the URLs in `text` and resolves them into packages on the Add links page (R1, R13).
    /// `deep_analyse` also scans the pages found on a page (R8).
    AddText {
        text: String,
        deep_analyse: bool,
    },
    /// Moves the downloadable links of Add links packages to Downloads and starts them, or keeps them
    /// paused ("Add paused"). Links that failed while being checked stay on Add links (the package splits).
    StartPending {
        packages: Vec<PackageId>,
        paused: bool,
    },
    /// Picks another variant (quality, audio only) of a link still on the Add links page. The size
    /// becomes the variant's; the file name gets the variant's container.
    SelectVariant {
        link: LinkId,
        index: usize,
    },
    /// Resolves the source URL of an Add links entry again (same package, same deep-analyse choice)
    /// and replaces the entry with the result. A found link stays restricted (`MediaItem::restricted`,
    /// SSRF guard): "Check again". `allow_local` is "Allow anyway" for a link blocked as a local
    /// address: the URL is then resolved like typed input, never blocked nor restricted.
    /// shortcut: a blocked extractor item is rechecked as its bare transfer URL, so the extractor's title,
    /// headers and variants are lost; re-run the page with that host allowed if users need them.
    Recheck {
        link: LinkId,
        allow_local: bool,
    },
    /// Renames an Add links package (sanitised: it becomes a folder name). A blank name is ignored.
    RenamePackage {
        package: PackageId,
        name: String,
    },
    /// Sets the folder of an Add links package inside the download folder (R13): a relative path, or an
    /// absolute one inside the download folder. Paths outside it (`..`, other absolute paths) are
    /// ignored. Blank = automatic again (the package's name, or the download folder for one file).
    SetPackageFolder {
        package: PackageId,
        folder: String,
    },
    /// Resumes paused or failed downloads. Links that failed while being checked are not started:
    /// [`Command::Recheck`] them on the Add links page.
    Start(Vec<LinkId>),
    /// Starts a download now, ignoring the parallel limits.
    ForceStart(LinkId),
    Pause(Vec<LinkId>),
    /// Removes entries from either page (R14a). Work data (`.part`, segments) is always deleted;
    /// finished files only with `delete_files`.
    Remove {
        links: Vec<LinkId>,
        delete_files: bool,
    },
    SetSpeedLimit {
        enabled: bool,
        bytes_per_sec: u64,
    },
    SetLimits {
        max_parallel: u32,
        max_per_host: u32,
    },
    /// Saves the settings and applies them at once: limits, speed limit, Click'n'Load on/off; chunks,
    /// file-exists policy, tool paths, video quality and archive options for downloads, resolves and
    /// extractions started afterwards (tool paths are detected again). The UI applies theme, language
    /// and clipboard watch from [`super::Snapshot::settings`].
    SetSettings(Box<Settings>),
    /// Installs yt-dlp after the user agreed (Q2): the app-managed copy from the latest GitHub release,
    /// checked against its SHA-256 (02 B8). If yt-dlp is installed already, updates it instead: the
    /// managed copy is downloaded again, others run `yt-dlp -U`. Progress and result in
    /// [`super::Snapshot::tools`].
    InstallYtDlp,
    /// Detects the external tools again and looks up the latest yt-dlp release now.
    CheckToolUpdates,
    /// Adds a site account (04 R14) at the end of the user's order and checks it. `id` comes from the
    /// caller (`AccountId::generate`), so it can follow the new row; a known id is ignored. `site` is a
    /// `rd_core::Site` key. A refused profile name or cookie file comes back as
    /// [`Event::AccountNotAdded`].
    AddAccount {
        id: AccountId,
        site: String,
        input: AccountInput,
    },
    /// Removes the account and deletes its imported cookie file.
    RemoveAccount(AccountId),
    /// One place up or down in the order yt-dlp tries the accounts in (Q-320).
    MoveAccount {
        id: AccountId,
        up: bool,
    },
    EnableAccount {
        id: AccountId,
        enabled: bool,
    },
    /// "Check now"; ignored while a check of that account runs.
    CheckAccount(AccountId),
    /// Checks every enabled account.
    CheckAllAccounts,
}

/// Where a new account's login comes from.
#[derive(Debug, Clone)]
pub enum AccountInput {
    /// Read live from the browser on every run; `profile` `None` = the browser's default.
    Browser {
        browser: Browser,
        profile: Option<String>,
    },
    /// A cookies.txt the user picked; the app keeps a private copy, the original is only read.
    CookieFile(PathBuf),
}

/// Things the UI should tell the user; everything else is in the [`super::Snapshot`].
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// URLs already on the Add links page or in Downloads; not added again (R14).
    Duplicates(Vec<Url>),
    /// All downloads of the package are done and its post-processing succeeded.
    PackageFinished(PackageId),
    PostProcessFailed {
        package: PackageId,
        reason: String,
    },
    /// The Click'n'Load server could not start, e.g. the port is in use.
    CnlUnavailable(String),
    /// Writing the database or the settings failed; it is retried with the next flush.
    StoreFailed(String),
    /// [`Command::AddAccount`] refused the site, the browser or the cookie file.
    AccountNotAdded {
        id: AccountId,
        reason: AccountRefusal,
    },
}

/// Why an account was not added; the UI words it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountRefusal {
    UnknownSite,
    /// A browser of a newer version.
    UnknownBrowser,
    /// The profile name holds characters yt-dlp gives a meaning (`:` `+` `/`), or starts with `-`.
    InvalidProfile,
    /// Not a cookies.txt file (Netscape format).
    NotCookieFile,
    /// The cookies.txt holds no cookie for the site.
    NoSiteCookie,
    /// The cookies.txt could not be read or stored.
    ReadError,
}

/// Events kept for a UI that does not drain them; older ones are dropped.
pub(super) const EVENT_BUFFER: usize = 256;

pub(super) type RepaintCallback = Arc<dyn Fn() + Send + Sync>;

/// Where events and "something changed" go: the bounded event queue and the UI's repaint callback.
#[derive(Clone)]
pub(super) struct Outlet {
    pub events: broadcast::Sender<Event>,
    pub repaint: Arc<Mutex<Option<RepaintCallback>>>,
}

impl Outlet {
    pub fn emit(&self, event: Event) {
        // Nobody listening is fine.
        let _ = self.events.send(event);
        self.wake();
    }

    pub fn wake(&self) {
        let callback = self
            .repaint
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // Called outside the lock, so the callback may set a new callback.
        if let Some(callback) = callback {
            callback();
        }
    }
}
