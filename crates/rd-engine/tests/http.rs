// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use std::convert::Infallible;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::stream::{self, StreamExt as _};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE, ETAG, IF_RANGE, LOCATION, RANGE,
};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rd_core::plugin::{DownloadCtx, DownloadError, DownloadOutcome, Downloader};
use rd_core::{Chunk, DownloadState, FileExistsPolicy, HttpState, Transfer};
use rd_engine::HttpDownloader;
use rd_net::transfer::RetryPolicy;
use tokio::net::TcpListener;
use url::Url;

const MIB: usize = 1024 * 1024;
/// Body bytes a cut response sends before the connection drops.
const CUT_AFTER: usize = 256 * 1024;

/// Local file server; behaviour is switched per test through its fields.
struct Server {
    data: Bytes,
    etag: Mutex<String>,
    ranges: bool,
    /// Answers this many requests with 503 first.
    unavailable: AtomicU32,
    /// Each response sends this many bytes, then hangs.
    stall_after: Mutex<Option<usize>>,
    /// This many responses send `CUT_AFTER` bytes, then drop the connection.
    cuts: AtomicU32,
    /// The ETag (file version) after the first cut response.
    etag_after_cut: Option<String>,
    /// Ranges not starting at 0 claim a wrong total size.
    wrong_total: bool,
    /// Responses starting at byte 0 are sent slowly.
    slow_start: bool,
    /// No Content-Length (chunked body); only meaningful without ranges.
    no_length: bool,
    redirect_to: Option<Url>,
    /// Some request carried Authorization or Cookie.
    saw_credentials: AtomicBool,
    /// Body bytes handed to the connection.
    served: Arc<AtomicU64>,
}

impl Server {
    fn new(data: Bytes) -> Self {
        Self {
            data,
            etag: Mutex::new("\"v1\"".to_owned()),
            ranges: true,
            unavailable: AtomicU32::new(0),
            stall_after: Mutex::new(None),
            cuts: AtomicU32::new(0),
            etag_after_cut: None,
            wrong_total: false,
            slow_start: false,
            no_length: false,
            redirect_to: None,
            saw_credentials: AtomicBool::new(false),
            served: Arc::new(AtomicU64::new(0)),
        }
    }

    async fn start(self: Arc<Self>) -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!(
            "http://{}/file.bin",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let server = Arc::clone(&self);
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |request| {
                        let server = Arc::clone(&server);
                        async move { Ok::<_, Infallible>(server.respond(&request)) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        url
    }

    fn respond(&self, request: &Request<Incoming>) -> Response<BoxBody<Bytes, Infallible>> {
        let headers = request.headers();
        if headers.contains_key(AUTHORIZATION) || headers.contains_key(COOKIE) {
            self.saw_credentials.store(true, Ordering::SeqCst);
        }
        if let Some(target) = &self.redirect_to {
            return Response::builder()
                .status(StatusCode::FOUND)
                .header(LOCATION, target.as_str())
                .body(Full::new(Bytes::new()).boxed())
                .unwrap();
        }
        if self
            .unavailable
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Full::new(Bytes::new()).boxed())
                .unwrap();
        }
        let len = self.data.len();
        let etag = self.etag.lock().unwrap().clone();
        // If-Range with an old version asks for the whole new file.
        let current = headers
            .get(IF_RANGE)
            .is_none_or(|validator| validator.as_bytes() == etag.as_bytes());
        let range = headers
            .get(RANGE)
            .filter(|_| self.ranges && current)
            .map(|value| parse_range(value.to_str().unwrap(), len));
        if range.is_some_and(|(from, _)| from >= len) {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(CONTENT_RANGE, format!("bytes */{len}"))
                .body(Full::new(Bytes::new()).boxed())
                .unwrap();
        }
        let (status, from, to) = match range {
            Some((from, to)) => (StatusCode::PARTIAL_CONTENT, from, to),
            None => (StatusCode::OK, 0, len),
        };
        let mut body = self.data.slice(from..to);
        let stall = *self.stall_after.lock().unwrap();
        if let Some(limit) = stall {
            body.truncate(limit);
        }
        let cut = self
            .cuts
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if cut {
            body.truncate(CUT_AFTER);
            if let Some(next) = &self.etag_after_cut {
                next.clone_into(&mut self.etag.lock().unwrap());
            }
        }
        let mut response = Response::builder().status(status).header(ETAG, etag);
        if !self.no_length {
            // Promises the whole range even when stalling or cutting, so the client keeps waiting.
            response = response.header(CONTENT_LENGTH, to - from);
        }
        if status == StatusCode::PARTIAL_CONTENT {
            let total = if self.wrong_total && from > 0 {
                len + 1
            } else {
                len
            };
            response = response.header(CONTENT_RANGE, format!("bytes {from}-{}/{total}", to - 1));
        }
        let served = Arc::clone(&self.served);
        let pieces = (0..body.len()).step_by(64 * 1024).map(move |at| {
            let piece = body.slice(at..body.len().min(at + 64 * 1024));
            served.fetch_add(piece.len() as u64, Ordering::SeqCst);
            Ok(Frame::data(piece))
        });
        let slow = self.slow_start && from == 0;
        let frames = stream::iter(pieces).then(move |frame| async move {
            if slow {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            frame
        });
        let body = if stall.is_some() {
            BodyExt::boxed(StreamBody::new(frames.chain(stream::pending())))
        } else if cut {
            // Ends the body short a moment later, so the sent bytes reach the client before the drop.
            let pause = stream::once(tokio::time::sleep(Duration::from_millis(50)));
            BodyExt::boxed(StreamBody::new(
                frames.chain(pause.filter_map(|()| async { None })),
            ))
        } else {
            BodyExt::boxed(StreamBody::new(frames))
        };
        response.body(body).unwrap()
    }
}

/// `bytes=a-` or `bytes=a-b` → `a..b+1`.
fn parse_range(value: &str, len: usize) -> (usize, usize) {
    let (from, to) = value
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    let to = if to.is_empty() {
        len
    } else {
        to.parse::<usize>().unwrap() + 1
    };
    (from.parse().unwrap(), to)
}

fn test_data(len: usize) -> Bytes {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect()
}

fn fast_retry() -> RetryPolicy {
    RetryPolicy {
        tries: 3,
        first_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(5),
    }
}

fn downloader(connections: u32) -> HttpDownloader {
    downloader_with(connections, FileExistsPolicy::Rename)
}

fn downloader_with(connections: u32, file_exists: FileExistsPolicy) -> HttpDownloader {
    HttpDownloader::new(
        rd_net::build_client().unwrap(),
        connections,
        file_exists,
        fast_retry(),
    )
}

/// Fails the test instead of hanging when a download never ends.
async fn within<F: Future>(future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .expect("timed out")
}

fn ctx(dir: &Path) -> DownloadCtx {
    DownloadCtx {
        headers: Vec::new(),
        part_path: dir.join("file.bin.part"),
        state: Arc::new(Mutex::new(None)),
        downloaded: Arc::new(AtomicU64::new(0)),
        expected_size: None,
    }
}

fn http(url: &Url) -> Transfer {
    Transfer::Http { url: url.clone() }
}

fn target(dir: &Path) -> PathBuf {
    dir.join("file.bin")
}

/// Starts a download against a stalling server and drops it once each connection flushed 1 MiB.
async fn abort_midway(server: &Server, url: &Url, ctx: &DownloadCtx) {
    *server.stall_after.lock().unwrap() = Some(MIB + MIB / 2);
    let downloader = downloader(4);
    let transfer = http(url);
    let download = downloader.download(&transfer, ctx);
    let flushed = async {
        while ctx.downloaded.load(Ordering::SeqCst) < 4 * MIB as u64 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    within(async {
        tokio::select! {
            result = download => panic!("download ended early: {result:?}"),
            () = flushed => {}
        }
    })
    .await;
    *server.stall_after.lock().unwrap() = None;
}

#[tokio::test]
async fn result_is_byte_identical_for_1_4_and_16_connections() {
    let data = test_data(5 * MIB + 7);
    let url = Arc::new(Server::new(data.clone())).start().await;
    for connections in [1, 4, 16] {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());

        downloader(connections)
            .download(&http(&url), &ctx)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(target(dir.path())).unwrap(),
            data,
            "{connections} connections"
        );
        assert!(!ctx.part_path.exists());
        let Some(DownloadState::Http(state)) = ctx.state.lock().unwrap().clone() else {
            panic!("no http state");
        };
        assert_eq!(state.chunks.len(), connections as usize);
        assert!(
            state
                .chunks
                .iter()
                .all(|chunk| chunk.done == chunk.end - chunk.start)
        );
    }
}

#[tokio::test]
async fn another_size_than_the_link_check_found_fails_instead_of_finishing() {
    let expected = 200 * MIB as u64;
    // A small error page sent with status 200, once with and once without Content-Length.
    for no_length in [false, true] {
        let server = Server {
            ranges: false,
            no_length,
            ..Server::new(test_data(1600))
        };
        let url = Arc::new(server).start().await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = DownloadCtx {
            expected_size: Some(expected),
            ..ctx(dir.path())
        };

        let result = within(downloader(4).download(&http(&url), &ctx)).await;

        assert!(
            matches!(result, Err(DownloadError::SizeChanged { expected: e, got: 1600 }) if e == expected),
            "no_length {no_length}: {result:?}"
        );
        assert!(!target(dir.path()).exists(), "no_length {no_length}");
    }
}

#[tokio::test]
async fn server_without_ranges_is_downloaded_over_one_connection() {
    let data = test_data(3 * MIB);
    let server = Arc::new(Server {
        ranges: false,
        ..Server::new(data.clone())
    });
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());

    within(downloader(4).download(&http(&url), &ctx))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
    assert_eq!(server.served.load(Ordering::SeqCst), data.len() as u64);
}

#[tokio::test]
async fn resume_after_abort_skips_written_bytes() {
    let data = test_data(16 * MIB);
    let server = Arc::new(Server::new(data.clone()));
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();
    // The resumed count starts at the stored bytes, so the right size is no `SizeChanged`.
    let ctx = DownloadCtx {
        expected_size: Some(data.len() as u64),
        ..ctx(dir.path())
    };
    abort_midway(&server, &url, &ctx).await;
    let served_before = server.served.load(Ordering::SeqCst);

    within(downloader(4).download(&http(&url), &ctx))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
    // The dropped resume probe may still push up to a socket buffer of extra bytes.
    let served_on_resume = server.served.load(Ordering::SeqCst) - served_before;
    assert!(
        served_on_resume <= (data.len() - 2 * MIB) as u64,
        "{served_on_resume}"
    );
}

#[tokio::test]
async fn changed_etag_restarts_from_zero() {
    let data = test_data(16 * MIB);
    let server = Arc::new(Server::new(data.clone()));
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    abort_midway(&server, &url, &ctx).await;
    *server.etag.lock().unwrap() = "\"v2\"".to_owned();
    let served_before = server.served.load(Ordering::SeqCst);

    within(downloader(4).download(&http(&url), &ctx))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
    let served_on_restart = server.served.load(Ordering::SeqCst) - served_before;
    assert!(
        served_on_restart >= data.len() as u64,
        "{served_on_restart}"
    );
}

#[tokio::test]
async fn service_unavailable_is_retried_until_success() {
    let data = test_data(2 * MIB);
    let server = Arc::new(Server::new(data.clone()));
    server.unavailable.store(2, Ordering::SeqCst);
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();

    within(downloader(4).download(&http(&url), &ctx(dir.path())))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
}

#[tokio::test]
async fn service_unavailable_fails_after_the_last_try() {
    let server = Arc::new(Server::new(test_data(MIB)));
    server.unavailable.store(3, Ordering::SeqCst);
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();

    let result = within(downloader(4).download(&http(&url), &ctx(dir.path()))).await;

    assert!(
        matches!(result, Err(DownloadError::Network(_))),
        "{result:?}"
    );
    assert_eq!(server.unavailable.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn existing_file_is_kept_and_the_download_renamed() {
    let data = test_data(1000);
    let url = Arc::new(Server::new(data.clone())).start().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(target(dir.path()), b"old").unwrap();

    let outcome = within(downloader(4).download(&http(&url), &ctx(dir.path())))
        .await
        .unwrap();

    let renamed = dir.path().join("file (1).bin");
    assert_eq!(
        outcome,
        DownloadOutcome::Completed {
            path: renamed.clone()
        }
    );
    assert_eq!(std::fs::read(target(dir.path())).unwrap(), b"old");
    assert_eq!(std::fs::read(renamed).unwrap(), data);
}

#[tokio::test]
async fn overwrite_policy_replaces_the_existing_file() {
    let data = test_data(1000);
    let url = Arc::new(Server::new(data.clone())).start().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(target(dir.path()), b"old").unwrap();

    let outcome = within(
        downloader_with(4, FileExistsPolicy::Overwrite).download(&http(&url), &ctx(dir.path())),
    )
    .await
    .unwrap();

    let path = target(dir.path());
    assert_eq!(outcome, DownloadOutcome::Completed { path });
    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
}

#[tokio::test]
async fn skip_policy_keeps_the_existing_file_without_a_request() {
    let server = Arc::new(Server::new(test_data(1000)));
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(target(dir.path()), b"old").unwrap();

    let outcome =
        within(downloader_with(4, FileExistsPolicy::Skip).download(&http(&url), &ctx(dir.path())))
            .await
            .unwrap();

    let path = target(dir.path());
    assert_eq!(outcome, DownloadOutcome::Skipped { path });
    assert_eq!(std::fs::read(target(dir.path())).unwrap(), b"old");
    assert_eq!(server.served.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn part_path_without_part_extension_is_rejected() {
    let url = Arc::new(Server::new(test_data(1000))).start().await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = DownloadCtx {
        part_path: target(dir.path()),
        ..ctx(dir.path())
    };

    let result = within(downloader(4).download(&http(&url), &ctx)).await;

    let invalid = matches!(&result, Err(DownloadError::Io(error))
        if error.kind() == std::io::ErrorKind::InvalidInput);
    assert!(invalid, "{result:?}");
}

#[tokio::test]
async fn chunk_with_a_wrong_content_range_fails_without_writing() {
    let server = Arc::new(Server {
        wrong_total: true,
        ..Server::new(test_data(4 * MIB))
    });
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());

    let result = within(downloader(4).download(&http(&url), &ctx)).await;

    assert!(
        matches!(result, Err(DownloadError::Network(_))),
        "{result:?}"
    );
    assert!(!target(dir.path()).exists());
    let Some(DownloadState::Http(state)) = ctx.state.lock().unwrap().clone() else {
        panic!("no http state");
    };
    assert!(state.chunks[1..].iter().all(|chunk| chunk.done == 0));
}

#[tokio::test]
async fn file_changed_before_a_chunk_retry_fails_instead_of_mixing_versions() {
    let server = Arc::new(Server {
        etag_after_cut: Some("\"v2\"".to_owned()),
        ..Server::new(test_data(3 * MIB))
    });
    server.cuts.store(1, Ordering::SeqCst);
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();

    // The retry sends If-Range "v1"; the server now has "v2" and answers 200 with the whole file.
    let result = within(downloader(1).download(&http(&url), &ctx(dir.path()))).await;

    assert!(
        matches!(result, Err(DownloadError::Network(_))),
        "{result:?}"
    );
    assert!(!target(dir.path()).exists());
}

#[tokio::test]
async fn chunks_cut_mid_stream_are_retried_from_where_they_stopped() {
    let data = test_data(4 * MIB);
    let server = Arc::new(Server::new(data.clone()));
    server.cuts.store(3, Ordering::SeqCst);
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();

    within(downloader(4).download(&http(&url), &ctx(dir.path())))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
    assert_eq!(server.cuts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn idle_connection_splits_a_slow_chunk() {
    let data = test_data(8 * MIB);
    let server = Server {
        slow_start: true,
        ..Server::new(data.clone())
    };
    let url = Arc::new(server).start().await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());

    within(downloader(2).download(&http(&url), &ctx))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
    let Some(DownloadState::Http(state)) = ctx.state.lock().unwrap().clone() else {
        panic!("no http state");
    };
    assert!(state.chunks.len() > 2, "{:?}", state.chunks);
}

#[tokio::test]
async fn unknown_size_is_downloaded_until_the_body_ends() {
    let data = test_data(3 * MIB + 5);
    let server = Server {
        ranges: false,
        no_length: true,
        ..Server::new(data.clone())
    };
    let url = Arc::new(server).start().await;
    let dir = tempfile::tempdir().unwrap();

    within(downloader(4).download(&http(&url), &ctx(dir.path())))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
}

#[tokio::test]
async fn empty_file_answered_with_416_gives_an_empty_file() {
    let url = Arc::new(Server::new(Bytes::new())).start().await;
    let dir = tempfile::tempdir().unwrap();

    within(downloader(4).download(&http(&url), &ctx(dir.path())))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), b"");
}

#[tokio::test]
async fn credentials_are_not_sent_to_another_origin_after_a_redirect() {
    let data = test_data(4 * MIB);
    let files = Arc::new(Server::new(data.clone()));
    let files_url = Arc::clone(&files).start().await;
    let entry = Arc::new(Server {
        redirect_to: Some(files_url),
        ..Server::new(Bytes::new())
    });
    let entry_url = Arc::clone(&entry).start().await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = DownloadCtx {
        headers: vec![
            ("authorization".to_owned(), "Bearer secret".to_owned()),
            ("Cookie".to_owned(), "session=secret".to_owned()),
        ],
        ..ctx(dir.path())
    };

    within(downloader(4).download(&http(&entry_url), &ctx))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
    assert!(entry.saw_credentials.load(Ordering::SeqCst));
    assert!(!files.saw_credentials.load(Ordering::SeqCst));
}

#[tokio::test]
async fn corrupt_stored_chunk_table_restarts_from_zero() {
    let data = test_data(4 * MIB);
    let len = data.len() as u64;
    let server = Arc::new(Server::new(data.clone()));
    let url = Arc::clone(&server).start().await;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    std::fs::write(&ctx.part_path, vec![0; data.len()]).unwrap();
    let overfull = Chunk {
        start: 0,
        end: len,
        done: len + 5,
    };
    *ctx.state.lock().unwrap() = Some(DownloadState::Http(HttpState {
        final_url: Some(url.clone()),
        size: Some(len),
        etag: Some("\"v1\"".to_owned()),
        last_modified: None,
        chunks: vec![overfull],
    }));

    within(downloader(4).download(&http(&url), &ctx))
        .await
        .unwrap();

    assert_eq!(std::fs::read(target(dir.path())).unwrap(), data);
    assert!(server.served.load(Ordering::SeqCst) >= len);
}

/// `cargo test -p rd-engine --release --test http -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "benchmark"]
async fn local_throughput() {
    let data = test_data(512 * MIB);
    let url = Arc::new(Server::new(data.clone())).start().await;
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();

    downloader(4)
        .download(&http(&url), &ctx(dir.path()))
        .await
        .unwrap();

    let seconds = started.elapsed().as_secs_f64();
    let mbit = data.len() as f64 * 8.0 / seconds / 1e6;
    println!("512 MiB in {seconds:.2} s = {mbit:.0} Mbit/s");
    assert_eq!(
        std::fs::metadata(target(dir.path())).unwrap().len(),
        data.len() as u64
    );
}

/// Downloads `seconds` worth of data at a 1 MiB/s limit over 4 connections and checks the time.
async fn assert_speed_limit_holds(seconds: usize) {
    let limit = MIB;
    let data = test_data(seconds * limit);
    let url = Arc::new(Server::new(data)).start().await;
    let dir = tempfile::tempdir().unwrap();
    let limiter = Arc::new(rd_net::RateLimiter::new(limit as u64));
    // Built first: creating the client loads the system proxy settings, which takes a moment.
    let downloader = downloader(4).with_rate_limiter(limiter);
    let started = Instant::now();

    downloader
        .download(&http(&url), &ctx(dir.path()))
        .await
        .unwrap();

    let took = started.elapsed().as_secs_f64();
    let speed = (seconds * limit) as f64 / took / limit as f64;
    println!("{seconds} MiB in {took:.2} s = {speed:.3} × limit");
    assert!((0.9..=1.1).contains(&speed), "speed {speed:.3} × limit");
}

#[tokio::test(flavor = "multi_thread")]
async fn speed_limit_holds_over_2_seconds() {
    assert_speed_limit_holds(2).await;
}

/// Spec "Done when" (±10 % over 10 s): `cargo test -p rd-engine --test http -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes 10 s"]
async fn speed_limit_holds_over_10_seconds() {
    assert_speed_limit_holds(10).await;
}
