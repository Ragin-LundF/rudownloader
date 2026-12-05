//! Test server and helpers shared by the HLS and DASH tests.

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use rd_core::plugin::DownloadCtx;
use rd_net::transfer::RetryPolicy;
use tokio::net::TcpListener;
use tokio::sync::watch;
use url::Url;

/// Serves files below `root`, with byte ranges. Requests for `held` paths wait until `release`.
pub struct Server {
    root: PathBuf,
    /// Answers range requests with the whole file (200).
    pub ignore_ranges: AtomicBool,
    /// Answers range requests with the range starting one byte later.
    pub shift_ranges: AtomicBool,
    /// `(path, bytes)`: the file at `path` changes to `bytes` once it was served the first time.
    pub change_after_first: Mutex<Option<(String, Vec<u8>)>>,
    requests: Mutex<HashMap<String, usize>>,
    /// Paths requested with an `Authorization` or `Cookie` header.
    pub credentialed: Mutex<Vec<String>>,
    held: Vec<String>,
    pub release: watch::Sender<bool>,
}

impl Server {
    pub fn new(root: &Path, held: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            root: root.to_path_buf(),
            ignore_ranges: AtomicBool::new(false),
            shift_ranges: AtomicBool::new(false),
            change_after_first: Mutex::new(None),
            requests: Mutex::new(HashMap::new()),
            credentialed: Mutex::new(Vec::new()),
            held: held.iter().map(|path| path.to_string()).collect(),
            release: watch::channel(false).0,
        })
    }

    pub fn requests(&self, path: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .get(path)
            .copied()
            .unwrap_or(0)
    }

    pub async fn start(self: &Arc<Self>) -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let server = Arc::clone(&server);
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                        let server = Arc::clone(&server);
                        async move { Ok::<_, Infallible>(server.answer(request).await) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        base
    }

    async fn answer(&self, request: Request<Incoming>) -> Response<Full<Bytes>> {
        let path = request.uri().path().trim_start_matches('/').to_owned();
        *self
            .requests
            .lock()
            .unwrap()
            .entry(path.clone())
            .or_default() += 1;
        let headers = request.headers();
        if headers.contains_key("authorization") || headers.contains_key("cookie") {
            self.credentialed.lock().unwrap().push(path.clone());
        }
        if self.held.contains(&path) {
            let _ = self
                .release
                .subscribe()
                .wait_for(|released| *released)
                .await;
        }
        let Ok(data) = std::fs::read(self.root.join(&path)) else {
            return Response::builder()
                .status(404)
                .body(Full::default())
                .unwrap();
        };
        let change =
            (self.change_after_first.lock().unwrap()).take_if(|(changed, _)| *changed == path);
        if let Some((_, bytes)) = change {
            std::fs::write(self.root.join(&path), bytes).unwrap();
        }
        let shift = usize::from(self.shift_ranges.load(Ordering::Relaxed));
        let range = request
            .headers()
            .get("range")
            .and_then(|value| value.to_str().ok()?.strip_prefix("bytes=")?.split_once('-'))
            .map(|(first, last)| {
                (
                    first.parse::<usize>().unwrap(),
                    last.parse::<usize>().unwrap(),
                )
            })
            .filter(|_| !self.ignore_ranges.load(Ordering::Relaxed))
            .map(|(first, last)| (first + shift, last));
        match range {
            Some((first, last)) => Response::builder()
                .status(206)
                .header(
                    "content-range",
                    format!("bytes {first}-{last}/{}", data.len()),
                )
                .body(Full::new(Bytes::copy_from_slice(&data[first..=last])))
                .unwrap(),
            None => Response::new(Full::new(Bytes::from(data))),
        }
    }
}

pub fn ffmpeg_installed() -> bool {
    let installed = Command::new("ffmpeg").arg("-version").output().is_ok()
        && Command::new("ffprobe").arg("-version").output().is_ok();
    if !installed {
        assert!(
            std::env::var_os("CI").is_none(),
            "ffmpeg/ffprobe must be installed on CI"
        );
        eprintln!("skipped: ffmpeg/ffprobe not installed");
    }
    installed
}

/// Stream types and duration as `ffprobe` reads them.
pub fn probe(path: &Path) -> (Vec<String>, f64) {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type:format=duration",
        ])
        .args(["-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "ffprobe rejects {}",
        path.display()
    );
    let mut lines: Vec<String> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    let duration = lines.pop().unwrap().parse().unwrap();
    (lines, duration)
}

/// Two quick tries, so error tests stay fast.
pub fn retry() -> RetryPolicy {
    RetryPolicy {
        tries: 2,
        first_delay: Duration::from_millis(10),
        max_delay: Duration::from_millis(10),
    }
}

pub fn ctx(part_path: PathBuf) -> DownloadCtx {
    DownloadCtx {
        headers: Vec::new(),
        part_path,
        state: Arc::new(Mutex::new(None)),
        downloaded: Arc::new(AtomicU64::new(0)),
        expected_size: None,
    }
}
