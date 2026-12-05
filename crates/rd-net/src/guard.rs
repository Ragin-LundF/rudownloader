//! The guarded client for links the user did not choose (SSRF guard, Q-313): it refuses to connect
//! to local addresses, whether they are in the URL, behind a name or behind a redirect.

use std::error::Error;
use std::fmt::Debug;
use std::future::{Future, ready};
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::{Attempt, Policy};
use tower_layer::Layer;
use tower_service::Service;
use url::Url;

use crate::{is_local_host, is_local_ip};

/// Hops the default reqwest policy follows too.
const MAX_REDIRECTS: usize = 10;

/// A guarded request tried to reach this machine or the local network.
#[derive(Debug, thiserror::Error)]
#[error("blocked: local address")]
pub struct LocalAddressRefused;

/// The guard could not read where a connection goes, so it refused it (fails closed).
#[derive(Debug, thiserror::Error)]
#[error("cannot read the connection target")]
pub(crate) struct UnreadableTarget;

/// Whether `error` (or one of its causes) is a [`LocalAddressRefused`].
pub fn refused_local(error: &(dyn Error + 'static)) -> bool {
    caused_by::<LocalAddressRefused>(error)
}

/// Whether `error` (or one of its causes) is an [`UnreadableTarget`].
pub(crate) fn unreadable_target(error: &(dyn Error + 'static)) -> bool {
    caused_by::<UnreadableTarget>(error)
}

fn caused_by<E: Error + 'static>(error: &(dyn Error + 'static)) -> bool {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if error.is::<E>() {
            return true;
        }
        cause = error.source();
    }
    false
}

/// Resolves a name and refuses it when any of its addresses is local, so a public-looking name
/// cannot point into the LAN.
/// shortcut: behind an HTTP proxy the proxy resolves the names, so only literal hosts are checked;
/// resolve through the proxy's DNS view if proxied users need the full check.
pub(crate) struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addresses: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if addresses.iter().any(|address| is_local_ip(address.ip())) {
                return Err(LocalAddressRefused.into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// Follows up to [`MAX_REDIRECTS`] hops, none of them to a local host.
pub(crate) fn guarded_redirects() -> Policy {
    Policy::custom(|attempt: Attempt| {
        if is_local_host(attempt.url()) {
            attempt.error(LocalAddressRefused)
        } else if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
    })
}

/// Refuses connections to a literal local host. Needed next to [`PublicOnly`] because reqwest never
/// asks the resolver for IP literals (e.g. segment URLs `http://169.254.169.254/…` in a manifest).
#[derive(Clone)]
pub(crate) struct LiteralGuard;

impl<S> Layer<S> for LiteralGuard {
    type Service = LiteralGuardService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        LiteralGuardService(inner)
    }
}

#[derive(Clone)]
pub(crate) struct LiteralGuardService<S>(S);

impl<S, R> Service<R> for LiteralGuardService<S>
where
    S: Service<R>,
    S::Future: Send + 'static,
    S::Response: Send + 'static,
    S::Error: From<LocalAddressRefused> + From<UnreadableTarget> + Send + 'static,
    R: Debug,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, request: R) -> Self::Future {
        match connection_target(&format!("{request:?}")) {
            Some(target) if !is_local_host(&target) => Box::pin(self.0.call(request)),
            Some(_) => Box::pin(ready(Err(LocalAddressRefused.into()))),
            None => Box::pin(ready(Err(UnreadableTarget.into()))),
        }
    }
}

/// The URI in reqwest's connector request, whose only public view is its `Debug` text
/// `Unnameable(<uri>)`. A changed format fails closed (no connection) and fails the tests.
/// Recheck this when reqwest or hyper-util is upgraded (written for reqwest 0.13.5, hyper-util 0.1.21).
fn connection_target(debug: &str) -> Option<Url> {
    let (_, rest) = debug.split_once('(')?;
    Url::parse(rest.strip_suffix(')')?).ok()
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use reqwest::Client;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;
    use rd_core::plugin::{DownloadError, ExtractError};

    use crate::transfer::{Failure, extract_error, send_get};

    /// Answers every request with `response` (a status line plus headers).
    async fn serve(response: String) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0; 4096];
                let _ = stream.read(&mut request).await;
                let reply = format!("{response}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        address
    }

    async fn redirect_to_local() -> Url {
        let target = serve("HTTP/1.1 200 OK".to_owned()).await;
        let location = format!("http://localhost:{}/file", target.port());
        let redirect = serve(format!("HTTP/1.1 302 Found\r\nLocation: {location}")).await;
        Url::parse(&format!("http://{redirect}/")).unwrap()
    }

    #[tokio::test]
    async fn the_guarded_client_refuses_a_literal_local_address_without_retrying() {
        let address = serve("HTTP/1.1 200 OK".to_owned()).await;
        let url = Url::parse(&format!("http://{address}/segment.ts")).unwrap();
        let clients = crate::build_clients().unwrap();

        let refused = send_get(&clients.guarded, &url, &[], None, None).await;
        let resolving = clients.guarded.get(url.clone()).send().await.unwrap_err();
        let opened = send_get(&clients.open, &url, &[], None, None).await;

        assert!(matches!(
            refused,
            Err(Failure::Fatal(DownloadError::LocalAddress))
        ));
        assert!(matches!(
            extract_error(resolving),
            ExtractError::LocalAddress
        ));
        assert!(opened.is_ok());
    }

    #[tokio::test]
    async fn a_redirect_to_a_local_host_is_refused_for_found_links_only() {
        let url = redirect_to_local().await;
        // The guarded client would refuse the local test server itself, so the redirect policy is
        // checked on a client that has only that policy.
        let guarded = Client::builder()
            .redirect(guarded_redirects())
            .build()
            .unwrap();

        let refused = guarded.get(url.clone()).send().await.unwrap_err();
        let followed = crate::build_client()
            .unwrap()
            .get(url)
            .send()
            .await
            .unwrap();

        assert!(refused.is_redirect());
        assert!(refused_local(&refused));
        assert_eq!(followed.url().path(), "/file");
    }

    #[tokio::test]
    async fn a_name_resolving_to_a_local_address_is_refused() {
        // `localhost` stands in for a public-looking name pointing into the LAN: any name whose
        // addresses include a local one is refused, offline.
        let result = PublicOnly
            .resolve(Name::from_str("localhost").unwrap())
            .await;

        let error = result.err().expect("refused");
        assert!(refused_local(error.as_ref()));
    }

    #[tokio::test]
    async fn the_guarded_client_refuses_an_ipv6_literal_local_address() {
        let clients = crate::build_clients().unwrap();

        let error = clients
            .guarded
            .get("http://[::1]:9/segment.ts")
            .send()
            .await
            .unwrap_err();

        assert!(refused_local(&error));
    }
}
