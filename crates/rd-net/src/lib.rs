use std::time::Duration;

pub use reqwest;
pub use reqwest::Client;

/// Builds the one HTTP client the app shares: rustls with system roots (certificate checks always on),
/// a cookie store, and the proxy from the environment/system settings.
pub fn build_client() -> reqwest::Result<Client> {
    Client::builder()
        .user_agent(concat!("RuDownloader/", env!("CARGO_PKG_VERSION")))
        .cookie_store(true)
        .connect_timeout(Duration::from_secs(30))
        // A stalled connection fails after this and is retried by the downloader.
        .read_timeout(Duration::from_secs(30))
        .build()
}
