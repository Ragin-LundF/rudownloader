//! Click'n'Load v2 server: receives links from local web pages and hands them to the caller.
//! It never starts downloads; any local page can call it, so it can only deliver links.

mod crypt;
mod handler;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::{AbortHandle, JoinSet};

/// The port Click'n'Load clients expect.
pub const DEFAULT_PORT: u16 = 9666;
/// Further connections are closed right away; any local page can open connections.
const MAX_CONNECTIONS: usize = 32;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Links received from one Click'n'Load request. `urls` are raw lines; the Core runs link extraction.
///
/// Every field is untrusted input from an arbitrary web page: the Core must sanitise `package`
/// (it becomes a folder name), `source` and `passwords` before using them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CnlLinks {
    pub urls: Vec<String>,
    pub package: Option<String>,
    pub passwords: Vec<String>,
    pub source: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum CnlError {
    #[error("port {port} is already in use, Click'n'Load is not available")]
    PortInUse { port: u16 },
    #[error("cannot start the Click'n'Load server on port {port}: {source}")]
    Bind { port: u16, source: std::io::Error },
}

/// A running server. Dropping it stops the server and its open connections.
#[derive(Debug)]
pub struct CnlServer {
    local_addr: SocketAddr,
    task: AbortHandle,
}

impl CnlServer {
    /// Binds to `127.0.0.1:port` (port 0 picks a free one) and delivers received links to `links`.
    pub async fn start(port: u16, links: mpsc::Sender<CnlLinks>) -> Result<Self, CnlError> {
        let bind_error = |source: std::io::Error| match source.kind() {
            std::io::ErrorKind::AddrInUse => CnlError::PortInUse { port },
            _ => CnlError::Bind { port, source },
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(bind_error)?;
        let local_addr = listener.local_addr().map_err(bind_error)?;
        let task = tokio::spawn(accept_loop(listener, links)).abort_handle();
        Ok(Self { local_addr, task })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl Drop for CnlServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn accept_loop(listener: TcpListener, links: mpsc::Sender<CnlLinks>) {
    // Owned here so aborting the loop also drops every open connection.
    let mut connections = JoinSet::new();
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(_) => {
                // e.g. out of file descriptors: back off instead of spinning.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        while connections.try_join_next().is_some() {}
        // No free slot: dropping the stream closes the connection.
        let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
            continue;
        };
        let links = links.clone();
        connections.spawn(async move {
            let service = service_fn(move |request| handler::handle(request, links.clone()));
            // A broken connection only affects its own request.
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_READ_TIMEOUT)
                .serve_connection(TokioIo::new(stream), service)
                .await;
            drop(slot);
        });
    }
}
