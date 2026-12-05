//! The composition root (03 "Extension points"): the only place that knows concrete extractors,
//! downloaders and post-processors and puts them into the registries.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rd_core::plugin::Downloader;
use rd_core::plugin::{
    DownloaderRegistry, Extractor, ExtractorRegistry, PostProcessor, PostProcessorChain,
};
use rd_core::{Account, AccountSource, Settings, Site};
use rd_engine::HttpDownloader;
use rd_extract::{
    GenericExtractor, MagentaMusikExtractor, PageScanExtractor, Pipeline, PipelineLimits,
};
use rd_media::dash::DashProbe;
use rd_media::hls::HlsProbe;
use rd_media::{DashDownloader, HlsDownloader};
use rd_net::transfer::RetryPolicy;
use rd_net::{Client, Clients, RateLimiter};
use rd_store::{
    KeychainPasswords, PasswordStore, SettingsError, Store, StoreError, load_settings,
    migrate_plain_passwords, plain_passwords, save_settings,
};
use rd_unpack::{ExtractOptions, ExtractPostProcessor};
use rd_ytdlp::{AccountCallback, CookieSource, Releases, YtDlp, YtDlpDownloader, YtDlpExtractor};
use tokio::sync::mpsc;

use super::Core;
use super::actor::{self, Parts};
use crate::accounts::{AccountStates, CookieStore};
use crate::tools::ToolSetup;

/// Where the core keeps its data, plus extensions to register next to the built-in ones.
pub struct CoreConfig {
    pub settings_file: PathBuf,
    pub database: PathBuf,
    /// Click'n'Load port; clients expect [`rd_cnl::DEFAULT_PORT`], 0 picks a free one (tests).
    pub cnl_port: u16,
    /// Holds the app-managed yt-dlp.
    pub tools_dir: PathBuf,
    /// Where yt-dlp releases are looked up and downloaded from.
    pub releases: Releases,
    /// The archive password list (R25); the OS keychain outside tests (Q12).
    pub passwords: Arc<dyn PasswordStore>,
    /// Imported cookie files of site accounts (04 R3).
    pub cookies: CookieStore,
    /// The user's home folder, where the browsers keep their cookies (account checks, 04 R7).
    /// `None` when unknown: browser accounts then cannot be checked.
    pub home: Option<PathBuf>,
    pub plugins: Plugins,
}

impl CoreConfig {
    /// `settings.toml`, `downloads.db`, `tools/` and `accounts/` in `data_dir`, the default Click'n'Load
    /// port, yt-dlp releases from GitHub, passwords in the keychain, no extra plugins.
    pub fn in_dir(data_dir: &Path) -> Self {
        Self {
            settings_file: data_dir.join("settings.toml"),
            database: data_dir.join("downloads.db"),
            cnl_port: rd_cnl::DEFAULT_PORT,
            tools_dir: data_dir.join("tools"),
            releases: Releases::github(),
            passwords: Arc::new(KeychainPasswords::new("RuDownloader")),
            cookies: CookieStore::in_dir(data_dir),
            home: std::env::home_dir(),
            plugins: Plugins::default(),
        }
    }
}

/// Extra extensions, registered after the built-in ones: a downloader replaces a built-in one with
/// the same protocol key, post-processors run after the built-in steps.
#[derive(Default, Clone)]
pub struct Plugins {
    pub extractors: Vec<Arc<dyn Extractor>>,
    pub downloaders: Vec<Arc<dyn Downloader>>,
    pub post_processors: Vec<Arc<dyn PostProcessor>>,
}

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("cannot create the HTTP client: {0}")]
    Http(#[from] rd_net::reqwest::Error),
    #[error("invalid extractor setup: {0}")]
    Extractors(String),
}

/// Loads settings and the stored lists, registers every extension and starts the core on the current
/// tokio runtime (resuming downloads that were running).
pub async fn build_core(config: CoreConfig) -> Result<Core, CoreError> {
    let mut settings = load_settings(&config.settings_file)?;
    match migrate_plain_passwords(&mut settings, config.passwords.as_ref()) {
        // The keychain has the list now; the plain copy goes at the next successful save.
        Ok(true) => {
            if let Err(error) = save_settings(&config.settings_file, &settings) {
                eprintln!("RuDownloader: settings not saved after moving the passwords: {error}");
            }
        }
        Ok(false) => {}
        // The plain list stays in the file and is moved at the next start.
        Err(error) => {
            eprintln!("RuDownloader: archive passwords not moved to the keychain: {error}")
        }
    }
    // Before any yt-dlp run can make a new copy.
    if let Err(error) = config.cookies.remove_temp_copies() {
        eprintln!("RuDownloader: leftover cookie copies not removed: {error}");
    }
    let store = Store::open(&config.database)?;
    let packages = store.load_packages()?;
    let post_processed = store.post_processed()?;
    let clients = rd_net::build_clients()?;
    let limiter = Arc::new(RateLimiter::new(actor::speed_limit(&settings)));
    let tools = ToolSetup {
        releases: config.releases,
        managed: config.tools_dir.join("yt-dlp"),
        ytdlp_path: settings.ytdlp_path.clone(),
        ffmpeg_path: settings.ffmpeg_path.clone(),
    };
    // yt-dlp runs report account use from the pipeline's and the scheduler's tasks.
    let (account_used, account_uses) = mpsc::unbounded_channel();
    let components = Components {
        clients,
        limiter: Arc::clone(&limiter),
        plugins: config.plugins,
        passwords: config.passwords,
        cookies: config.cookies,
        on_account_use: Arc::new(move |url, used| {
            // The core stopped: nothing left to tell.
            let _ = account_used.send((url.clone(), used));
        }),
    };
    // Without yt-dlp: the core looks it up after the window is up (start-up NFR, T17).
    let Assembled {
        pipeline,
        registry,
        chain,
    } = components.assemble(&settings, None, &AccountStates::new())?;
    Ok(actor::spawn(Parts {
        settings,
        settings_file: config.settings_file,
        store,
        packages,
        post_processed,
        pipeline,
        registry,
        chain,
        limiter,
        cnl_port: config.cnl_port,
        tools,
        components,
        account_uses,
        home: config.home,
    })
    .await)
}

pub(super) const DISCOVER_TIMEOUT: Duration = Duration::from_secs(5);

/// Not installed is a normal state: the backend then answers "unsupported" and the app works without
/// it (R9) until the user installs the managed copy, which it then uses without a restart.
pub(super) async fn discover_ytdlp(settings: &Settings, managed: &Path) -> Option<YtDlp> {
    if !settings.ytdlp_enabled {
        return None;
    }
    // A hanging program must not stall the core; it then counts as not found.
    let found = tokio::time::timeout(
        DISCOVER_TIMEOUT,
        YtDlp::discover(settings.ytdlp_path.as_deref(), managed),
    )
    .await;
    usable_ytdlp(settings, managed, found.ok().and_then(Result::ok))
}

/// The yt-dlp the backend uses after a lookup: the one `found`, else where it is expected.
pub(super) fn usable_ytdlp(
    settings: &Settings,
    managed: &Path,
    found: Option<YtDlp>,
) -> Option<YtDlp> {
    if !settings.ytdlp_enabled {
        return None;
    }
    let fallback = || {
        let path = settings.ytdlp_path.clone();
        YtDlp::expected_at(path.unwrap_or_else(|| managed.to_path_buf()))
    };
    Some(found.unwrap_or_else(fallback))
}

/// What the parts built from the settings need; kept by the core, so new settings apply without a
/// restart (03 R28).
pub(super) struct Components {
    clients: Clients,
    limiter: Arc<RateLimiter>,
    plugins: Plugins,
    passwords: Arc<dyn PasswordStore>,
    pub cookies: CookieStore,
    on_account_use: AccountCallback,
}

/// The parts that depend on the settings.
pub(super) struct Assembled {
    pub pipeline: Pipeline,
    pub registry: DownloaderRegistry,
    pub chain: PostProcessorChain,
}

impl Components {
    /// `accounts` are the accounts' states: `bad` ones are left out of yt-dlp's list.
    pub fn assemble(
        &self,
        settings: &Settings,
        ytdlp: Option<YtDlp>,
        accounts: &AccountStates,
    ) -> Result<Assembled, CoreError> {
        let Plugins {
            extractors,
            downloaders,
            post_processors,
        } = self.plugins.clone();
        let ytdlp = ytdlp.map(|ytdlp| YtDlpParts {
            ytdlp,
            cookies: cookie_sources(settings, accounts, &self.cookies),
            on_account_use: Arc::clone(&self.on_account_use),
        });
        let registry_on = |client: &Client, any_url_ytdlp: bool| {
            let all = built_in_extractors(client, ytdlp.as_ref(), any_url_ytdlp)?
                .into_iter()
                .chain(extractors.iter().cloned())
                .collect();
            ExtractorRegistry::new(all).map_err(|error| CoreError::Extractors(error.to_string()))
        };
        // shortcut: yt-dlp runs as an external program that the guard cannot reach, so found links
        // still go to it for its known hosts (public video sites), which may hand out any URL. Only its
        // any-URL fallback is left out for them. Pass yt-dlp a proxy or address filter to close this.
        let pipeline = Pipeline::new(
            registry_on(&self.clients.open, true)?,
            registry_on(&self.clients.guarded, false)?,
            Arc::new(settings.clone()),
            PipelineLimits::default(),
        );
        let mut registry = DownloaderRegistry::default();
        let ytdlp = ytdlp.map(|ytdlp| ytdlp_downloader(settings, ytdlp, &self.limiter));
        for downloader in built_in_downloaders(settings, &self.clients.open, &self.limiter)
            .into_iter()
            .chain(ytdlp.clone())
            .chain(downloaders)
        {
            registry.register(downloader);
        }
        // Plugin downloaders stay out: one for http/hls/dash would replace the guarded built-in, so
        // restricted items of plugin protocols are refused until the user allows them.
        // shortcut: yt-dlp is registered as it is (the gap above), for the items its known-hosts
        // extractor hands out.
        for downloader in built_in_downloaders(settings, &self.clients.guarded, &self.limiter)
            .into_iter()
            .chain(ytdlp)
        {
            registry.register_guarded(downloader);
        }
        let mut chain = PostProcessorChain::default();
        let extract = ExtractOptions {
            to_subfolder: settings.extract_to_subfolder,
            delete_archives: settings.delete_archives_after_extract,
        };
        let passwords = Arc::clone(&self.passwords);
        // Still in the settings while moving them to the keychain fails (it is tried at each start).
        let plain = plain_passwords(settings);
        // shortcut: no package password yet (R25: it would come first); only the settings list.
        chain.push(Arc::new(ExtractPostProcessor::new(
            extract,
            Arc::new(move |_| {
                let mut list = passwords.load().unwrap_or_else(|error| {
                    eprintln!("RuDownloader: archive passwords unavailable: {error}");
                    Vec::new()
                });
                for password in &plain {
                    if !list.contains(password) {
                        list.push(password.clone());
                    }
                }
                list
            }),
        )));
        for step in post_processors {
            chain.push(step);
        }
        Ok(Assembled {
            pipeline,
            registry,
            chain,
        })
    }
}

/// yt-dlp and what its known-hosts extractor and its downloader get for site accounts.
struct YtDlpParts {
    ytdlp: YtDlp,
    cookies: Vec<CookieSource>,
    on_account_use: AccountCallback,
}

/// The enabled accounts that are not `bad`, in the user's order (Q-320). Accounts of unknown sites
/// or sources (settings of a newer version) are left out.
fn cookie_sources(
    settings: &Settings,
    states: &AccountStates,
    store: &CookieStore,
) -> Vec<CookieSource> {
    settings
        .accounts
        .iter()
        .filter(|account| account.enabled)
        .filter(|account| !states.get(&account.id).is_some_and(|state| state.is_bad()))
        .filter_map(|account| cookie_source(account, store))
        .collect()
}

pub(super) fn cookie_source(account: &Account, store: &CookieStore) -> Option<CookieSource> {
    let site = Site::by_key(&account.site)?;
    match &account.source {
        AccountSource::Browser { browser, profile } => {
            CookieSource::browser(account.id, site, browser.clone(), profile.clone()).ok()
        }
        AccountSource::CookieFile { .. } => Some(CookieSource::file(
            account.id,
            site,
            store.master(account.id),
        )),
        AccountSource::Other(_) => None,
    }
}

/// `any_url_ytdlp` adds yt-dlp's fallback, which tries any URL (only for the open registry).
fn built_in_extractors(
    client: &Client,
    ytdlp: Option<&YtDlpParts>,
    any_url_ytdlp: bool,
) -> Result<Vec<Arc<dyn Extractor>>, CoreError> {
    let hls = Arc::new(HlsProbe::new(client.clone()));
    let magenta = MagentaMusikExtractor::new(client.clone(), hls.clone())
        .map_err(|error| CoreError::Extractors(error.to_string()))?;
    let mut extractors: Vec<Arc<dyn Extractor>> = vec![
        Arc::new(magenta),
        Arc::new(GenericExtractor::new(
            client.clone(),
            hls,
            Arc::new(DashProbe::new(client.clone())),
        )),
        Arc::new(PageScanExtractor::new(client.clone())),
    ];
    if let Some(parts) = ytdlp {
        extractors.push(Arc::new(
            YtDlpExtractor::hosts(parts.ytdlp.clone())
                .with_cookies(parts.cookies.clone(), Arc::clone(&parts.on_account_use)),
        ));
        if any_url_ytdlp {
            extractors.push(Arc::new(YtDlpExtractor::fallback(parts.ytdlp.clone())));
        }
    }
    Ok(extractors)
}

/// The HTTP, HLS and DASH downloaders on `client`.
fn built_in_downloaders(
    settings: &Settings,
    client: &Client,
    limiter: &Arc<RateLimiter>,
) -> Vec<Arc<dyn Downloader>> {
    let retry = RetryPolicy::default();
    let (exists, ffmpeg) = (settings.file_exists, settings.ffmpeg_path.clone());
    vec![
        Arc::new(
            HttpDownloader::new(client.clone(), settings.chunks_per_download, exists, retry)
                .with_rate_limiter(Arc::clone(limiter)),
        ),
        Arc::new(
            HlsDownloader::new(client.clone(), exists, retry, ffmpeg.clone())
                .with_rate_limiter(Arc::clone(limiter)),
        ),
        Arc::new(
            DashDownloader::new(client.clone(), exists, retry, ffmpeg)
                .with_rate_limiter(Arc::clone(limiter)),
        ),
    ]
}

fn ytdlp_downloader(
    settings: &Settings,
    parts: YtDlpParts,
    limiter: &Arc<RateLimiter>,
) -> Arc<dyn Downloader> {
    let (exists, ffmpeg) = (settings.file_exists, settings.ffmpeg_path.clone());
    Arc::new(
        YtDlpDownloader::new(parts.ytdlp, exists, ffmpeg)
            .with_rate_limiter(Arc::clone(limiter))
            .with_cookies(parts.cookies, parts.on_account_use),
    )
}
