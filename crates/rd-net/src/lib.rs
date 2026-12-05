use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

mod guard;
mod local_host;
mod rate_limiter;
pub mod transfer;

pub use guard::{LocalAddressRefused, refused_local};
pub use local_host::{is_local_host, is_local_ip};
pub use rate_limiter::RateLimiter;

pub use reqwest;
pub use reqwest::Client;
use reqwest::ClientBuilder;
use reqwest::cookie::Jar;

/// The two clients of the app, sharing one cookie store.
pub struct Clients {
    /// For what the user chose: typed, pasted, dropped and Click'n'Load links.
    pub open: Client,
    /// For links found by the page scan or an extractor (Q-313): refuses local addresses in the
    /// URL, behind a name (resolver) and behind redirects.
    pub guarded: Client,
}

/// Builds the one HTTP client the app shares: rustls with system roots (certificate checks always on),
/// a cookie store, and the proxy from the environment/system settings.
pub fn build_client() -> reqwest::Result<Client> {
    base_client(Arc::new(Jar::default())).build()
}

/// The shared client plus its guarded twin.
pub fn build_clients() -> reqwest::Result<Clients> {
    build_clients_resolving(&[])
}

/// [`build_clients`] whose guarded client takes `hosts` to fixed addresses without the name check:
/// lets tests serve a "public" host from a local test server. Never use it in the app.
#[doc(hidden)]
pub fn build_clients_resolving(hosts: &[(&str, SocketAddr)]) -> reqwest::Result<Clients> {
    let cookies = Arc::new(Jar::default());
    let mut guarded = base_client(Arc::clone(&cookies));
    for (host, address) in hosts {
        guarded = guarded.resolve(host, *address);
    }
    Ok(Clients {
        open: base_client(cookies).build()?,
        guarded: guarded
            .dns_resolver(Arc::new(guard::PublicOnly))
            .redirect(guard::guarded_redirects())
            .connector_layer(guard::LiteralGuard)
            .build()?,
    })
}

fn base_client(cookies: Arc<Jar>) -> ClientBuilder {
    Client::builder()
        .user_agent(concat!("RuDownloader/", env!("CARGO_PKG_VERSION")))
        .cookie_provider(cookies)
        .connect_timeout(Duration::from_secs(30))
        // A stalled connection fails after this and is retried by the downloader.
        .read_timeout(Duration::from_secs(30))
}
