// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use rd_core::plugin::{ExtractError, Extractor, ManifestProbe, ResolveCtx};
use rd_core::{MediaItem, Resolved, Settings, Transfer, Variant};
use rd_extract::GenericExtractor;
use tokio::net::TcpListener;
use url::Url;

/// Answers every path with the route of the same name: status, headers and a short body.
/// `/redirect/<n>` redirects n times, then to `/files/name.zip`; `/loop` redirects to itself.
/// The body is 5 bytes, except for `/big` (3 MiB).
fn route(path: &str) -> (u16, Vec<(&'static str, String)>) {
    let headers =
        |pairs: &[(&'static str, &str)]| pairs.iter().map(|(k, v)| (*k, v.to_string())).collect();
    if let Some(n) = path
        .strip_prefix("/redirect/")
        .and_then(|n| n.parse::<u32>().ok())
    {
        let next = if n == 0 {
            "/files/name.zip".to_owned()
        } else {
            format!("/redirect/{}", n - 1)
        };
        return (302, vec![("location", next)]);
    }
    match path {
        "/loop" => (302, headers(&[("location", "/loop")])),
        "/video" => (
            206,
            headers(&[
                ("content-type", "video/mp4"),
                ("content-range", "bytes 0-4/1000"),
            ]),
        ),
        "/files/name.zip" => (200, headers(&[("content-type", "application/zip")])),
        "/attachment" => (
            200,
            headers(&[
                ("content-type", "text/html"),
                (
                    "content-disposition",
                    "attachment; filename*=UTF-8''r%C3%A9sum%C3%A9.pdf",
                ),
            ]),
        ),
        "/inline.html" => (
            200,
            headers(&[
                ("content-type", "text/html"),
                ("content-disposition", "inline; filename=\"page.html\""),
            ]),
        ),
        "/inline-image" => (
            200,
            headers(&[
                ("content-type", "image/png"),
                ("content-disposition", "inline; filename=\"pic.png\""),
            ]),
        ),
        "/octet" => (200, headers(&[("content-type", "binary/octet-stream")])),
        "/report.docx" => (
            200,
            headers(&[(
                "content-type",
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            )]),
        ),
        "/empty" => (416, headers(&[("content-range", "bytes */0")])),
        // No type, no range or ETag hints: only its size (> 2 MiB, see `body`) makes it a file.
        "/big" => (200, Vec::new()),
        "/font" => (200, headers(&[("content-type", "font/woff2")])),
        "/no-type-ranges" => (200, headers(&[("accept-ranges", "bytes")])),
        "/no-type-etag" => (200, headers(&[("etag", "\"abc\"")])),
        "/no-type-weak-etag" => (200, headers(&[("etag", "W/\"abc\"")])),
        "/subs.srt" => (200, headers(&[("content-type", "text/plain")])),
        "/notes.txt" => (200, headers(&[("content-type", "text/plain")])),
        "/api" => (200, headers(&[("content-type", "application/json")])),
        "/page" => (
            200,
            headers(&[("content-type", "text/html; charset=utf-8")]),
        ),
        "/live" => (
            200,
            headers(&[("content-type", "application/vnd.apple.mpegurl")]),
        ),
        "/stream/index.m3u8" => (200, headers(&[("content-type", "text/plain")])),
        "/cdn/list.m3u8" => (
            200,
            headers(&[("content-type", "application/octet-stream")]),
        ),
        "/live-params" => (
            200,
            headers(&[("content-type", "Application/X-MpegURL; charset=UTF-8")]),
        ),
        "/dash" => (200, headers(&[("content-type", "application/dash+xml")])),
        "/movie.mpd" => (200, headers(&[("content-type", "text/xml")])),
        "/locked" => (401, Vec::new()),
        "/forbidden" => (403, Vec::new()),
        "/gone" => (410, Vec::new()),
        _ if path.starts_with("/error") => (500, Vec::new()),
        _ => (404, Vec::new()),
    }
}

const HLS_PATHS: [&str; 4] = [
    "/live",
    "/live-params",
    "/stream/index.m3u8",
    "/cdn/list.m3u8",
];

/// Stands in for rd-media's HLS or DASH probe: one variant pointing at the manifest it was asked about.
struct OneVariant {
    dash: bool,
}

#[async_trait]
impl ManifestProbe for OneVariant {
    async fn variants(&self, url: &Url) -> Result<Vec<Variant>, ExtractError> {
        let transfer = if self.dash {
            Transfer::Dash {
                mpd: url.clone(),
                video: None,
                audio: None,
            }
        } else {
            Transfer::Hls {
                master_or_media: url.clone(),
                variant_id: String::new(),
            }
        };
        Ok(vec![Variant {
            label: "mp4".to_owned(),
            transfer,
            height: None,
            bitrate: None,
            codecs: None,
            container: "mp4".to_owned(),
            size: None,
            audio_only: false,
        }])
    }
}

async fn start_server(requests: Arc<AtomicUsize>) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let requests = Arc::clone(&requests);
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    requests.fetch_add(1, Ordering::SeqCst);
                    let path = request.uri().path();
                    let body = if path == "/big" {
                        Bytes::from(vec![0; 3 * 1024 * 1024])
                    } else {
                        Bytes::from_static(b"12345")
                    };
                    let (status, headers) = route(path);
                    let mut response = Response::builder().status(status);
                    for (name, value) in headers {
                        response = response.header(name, value);
                    }
                    let body = Full::new(body);
                    async move { Ok::<_, Infallible>(response.body(body).unwrap()) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    base
}

struct Probe {
    base: Url,
    requests: Arc<AtomicUsize>,
    extractor: GenericExtractor,
}

impl Probe {
    async fn start() -> Self {
        let requests = Arc::new(AtomicUsize::new(0));
        let base = start_server(Arc::clone(&requests)).await;
        let extractor = GenericExtractor::new(
            rd_net::build_client().unwrap(),
            Arc::new(OneVariant { dash: false }),
            Arc::new(OneVariant { dash: true }),
        );
        Self {
            base,
            requests,
            extractor,
        }
    }

    async fn resolve(&self, path: &str) -> Result<Resolved, ExtractError> {
        let ctx = ResolveCtx {
            settings: Arc::new(Settings::default()),
            depth: 0,
            scan_depth: 1,
        };
        self.extractor
            .resolve(&self.base.join(path).unwrap(), &ctx)
            .await
    }

    async fn item(&self, path: &str) -> MediaItem {
        match self.resolve(path).await {
            Ok(Resolved::Items(mut items)) if items.len() == 1 => items.remove(0),
            other => panic!("{path}: expected one item, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn direct_file_takes_one_request_and_reports_name_size_and_type() {
    let probe = Probe::start().await;

    let item = probe.item("/video").await;

    assert_eq!(probe.requests.load(Ordering::SeqCst), 1);
    assert_eq!(item.file_name, "video.mp4");
    assert_eq!((item.size, item.variants[0].size), (Some(1000), Some(1000)));
    assert_eq!(item.variants.len(), 1);
    assert_eq!(item.variants[0].container, "mp4");
    assert_eq!(
        item.variants[0].transfer,
        Transfer::Http {
            url: probe.base.join("/video").unwrap()
        }
    );
}

#[tokio::test]
async fn header_rules_classify_files() {
    let probe = Probe::start().await;
    let files = [
        ("/attachment", "résumé.pdf"),
        ("/inline-image", "pic.png"),
        ("/octet", "octet"),
        ("/font", "font"),
        ("/no-type-ranges", "no-type-ranges"),
        ("/no-type-etag", "no-type-etag"),
        ("/subs.srt", "subs.srt"),
        ("/report.docx", "report.docx"),
        ("/big", "big"),
    ];
    for (path, name) in files {
        let item = probe.item(path).await;
        assert_eq!(item.file_name, name, "{path}");
        assert!(
            matches!(item.variants[0].transfer, Transfer::Http { .. }),
            "{path}"
        );
    }
}

#[tokio::test]
async fn range_not_satisfiable_is_an_empty_file() {
    let probe = Probe::start().await;

    let item = probe.item("/empty").await;

    assert_eq!(item.file_name, "empty");
    assert_eq!(item.size, Some(0));
    assert!(matches!(item.variants[0].transfer, Transfer::Http { .. }));
}

#[tokio::test]
async fn pages_and_text_are_left_to_the_next_extractor() {
    let probe = Probe::start().await;
    for path in [
        "/page",
        "/inline.html",
        "/notes.txt",
        "/api",
        "/no-type-weak-etag",
    ] {
        let result = probe.resolve(path).await;
        assert!(
            matches!(result, Err(ExtractError::Unsupported)),
            "{path}: {result:?}"
        );
    }
}

#[tokio::test]
async fn manifests_become_hls_or_dash_items() {
    let probe = Probe::start().await;
    for path in HLS_PATHS {
        let item = probe.item(path).await;
        let manifest = probe.base.join(path).unwrap();
        assert!(
            matches!(&item.variants[0].transfer, Transfer::Hls { master_or_media, .. } if *master_or_media == manifest),
            "{path}"
        );
    }
    let stream = probe.item("/stream/index.m3u8").await;
    assert_eq!(stream.file_name, "index.mp4");

    for path in ["/dash", "/movie.mpd"] {
        let item = probe.item(path).await;
        let manifest = probe.base.join(path).unwrap();
        assert!(
            matches!(&item.variants[0].transfer, Transfer::Dash { mpd, .. } if *mpd == manifest),
            "{path}"
        );
    }
}

#[tokio::test]
async fn redirects_are_followed_and_name_comes_from_the_final_url() {
    let probe = Probe::start().await;

    let item = probe.item("/redirect/3").await;

    assert_eq!(item.file_name, "name.zip");
    assert_eq!(item.source_url, probe.base.join("/redirect/3").unwrap());
    assert_eq!(
        item.variants[0].transfer,
        Transfer::Http {
            url: item.source_url.clone()
        }
    );
}

#[tokio::test]
async fn too_many_redirects_and_bad_status_codes_are_errors() {
    let probe = Probe::start().await;
    for path in ["/loop", "/redirect/10", "/error"] {
        let result = probe.resolve(path).await;
        assert!(
            matches!(result, Err(ExtractError::Network(_))),
            "{path}: {result:?}"
        );
    }
    for path in ["/locked", "/forbidden"] {
        let result = probe.resolve(path).await;
        assert!(
            matches!(result, Err(ExtractError::NeedsLogin)),
            "{path}: {result:?}"
        );
    }
    let gone = probe.resolve("/gone").await;
    assert!(matches!(gone, Err(ExtractError::Offline)), "{gone:?}");
    let ten_hops = probe.item("/redirect/9").await;
    assert_eq!(ten_hops.file_name, "name.zip");
}
