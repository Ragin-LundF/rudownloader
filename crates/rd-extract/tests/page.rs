// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt as _, Full, StreamBody};
use hyper::body::Frame;
use hyper::body::Incoming;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use rd_core::plugin::{ExtractError, Extractor, ExtractorRegistry, ManifestProbe, ResolveCtx};
use rd_core::{MediaItem, Resolved, Settings, Variant};
use rd_extract::{GenericExtractor, PageScanExtractor, Pipeline, PipelineLimits};
use tokio::net::TcpListener;
use url::Url;

const PADDING: usize = 5 * 1024 * 1024;

/// Fixture pages by path; every other path ending in a media extension is a small `video/mp4` file.
fn page(path: &str) -> Option<String> {
    let html = match path {
        "/video-tag" => r#"<video src="/v/clip.webm" poster="/p.jpg"></video>"#.to_owned(),
        "/sources" => r#"<video><source src="hd.mp4"><source src="https://cdn.example/sd.mp4"></video>
            <audio src="//cdn.example/song.mp3">"#
            .to_owned(),
        "/og" => r#"<html><head>
            <meta property="og:video" content="https://cdn.example/og.mp4">
            <meta property="og:video:type" content="video/mp4">
            <meta property="og:audio:secure_url" content="/og.m4a">
            <meta property="og:image" content="/og.jpg"></head></html>"#
            .to_owned(),
        "/json-ld" => r#"<script type="application/ld+json">
            {"@type": "VideoObject", "contentUrl": "https:\/\/cdn.example\/watch?id=7"}</script>"#
            .to_owned(),
        "/player" => r#"<script>var player = setup({file: "https://cdn.example/live/index.m3u8?token=a1"});
            </script><script src="https://cdn.example/app.js"></script>"#
            .to_owned(),
        "/greedy" => r#"<script>play("https://h.example/vod/mp4:clip.mp4/playlist.m3u8");
            play('https://media.zip/a.mp4'); go("https://media.zip"); go("https://h.example/a.mp4/info")
            </script>"#
            .to_owned(),
        "/escaped" => r#"<script type="application/ld+json">{"@type": "VideoObject",
            "contentUrl": ["https:\u002F\u002Fcdn.example\u002Fa.mp4?x=1\u0026y=2", "/b.webm"]}</script>
            <script>var src = "https:\/\/cdn.example\/c.m3u8\u0022";</script>"#
            .to_owned(),
        "/schemes" => r#"<video src="data:video/mp4;base64,AAAA"></video><video src="javascript:play()"></video>
            <a href="files/a.zip?x=1&amp;y=2">a</a>"#
            .to_owned(),
        "/archives" => r#"<ul><li><a href="files/part1.ZIP">1</a><li><a href="files/part2.rar">2</a>
            <li><a href="files/part3.7z">3</a><li><a href="/about.html">about</a>
            <li><a href="mailto:me@example.com">mail</a><li><a href="files/part1.ZIP#again">1</a></ul>"#
            .to_owned(),
        "/relative-base" => r#"<head><base target="_blank"><base href="/mirror/dl/"></head>
            <a href="a.zip">a</a>"#
            .to_owned(),
        "/based" => r#"<head><base href="https://mirror.example/dl/"></head>
            <a href="a.zip">a</a><a href="../b.mp3">b</a>"#
            .to_owned(),
        "/self" => r#"<a href="/self">me</a><a href="/self#top">me</a><video src="/a.mp4"></video>
            <video src="/other"></video><script>"/self"</script>"#
            .to_owned(),
        "/other" => r#"<a href="/self">back</a><video src="/b.mp4"></video>"#.to_owned(),
        "/big" => format!(
            r#"<a href="/first.zip">1</a><!--{}--><a href="/late.zip">2</a>"#,
            "x".repeat(PADDING)
        ),
        "/nothing" => "<p>No media here.</p>".to_owned(),
        _ => return None,
    };
    Some(html)
}

/// [`PADDING`] in 64 KiB frames without Content-Length, between a link before and after the cap.
fn chunked_big_page() -> BoxBody<Bytes, Infallible> {
    let frame = |text: String| Ok::<_, Infallible>(Frame::data(Bytes::from(text)));
    let padding = (0..PADDING / 65_536).map(move |_| frame("x".repeat(65_536)));
    let frames = std::iter::once(frame(r#"<a href="/first.zip">1</a><!--"#.to_owned()))
        .chain(padding)
        .chain(std::iter::once(frame(
            r#"--><a href="/late.zip">2</a>"#.to_owned(),
        )));
    StreamBody::new(futures_util::stream::iter(frames)).boxed()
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
                    let (content_type, body) = match page(path) {
                        Some(html) => (
                            "text/html; charset=utf-8",
                            Full::new(Bytes::from(html)).boxed(),
                        ),
                        // Ä in windows-1252.
                        None if path == "/latin1" => (
                            "text/html; charset=windows-1252",
                            Full::new(Bytes::from_static(b"<a href=\"/\xc4rger.zip\">x</a>"))
                                .boxed(),
                        ),
                        None if path == "/chunked" => ("text/html", chunked_big_page()),
                        None => ("video/mp4", Full::new(Bytes::from_static(b"12345")).boxed()),
                    };
                    let response = Response::builder()
                        .header("content-type", content_type)
                        .body(body)
                        .unwrap();
                    async move { Ok::<_, Infallible>(response) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    base
}

fn ctx(depth: u32) -> ResolveCtx {
    ResolveCtx {
        settings: Arc::new(Settings::default()),
        depth,
        scan_depth: 1,
    }
}

fn client() -> rd_net::Client {
    rd_net::build_client().unwrap()
}

async fn scan(base: &Url, path: &str, depth: u32) -> Result<Resolved, ExtractError> {
    PageScanExtractor::new(client())
        .resolve(&base.join(path).unwrap(), &ctx(depth))
        .await
}

fn links(result: Result<Resolved, ExtractError>) -> Vec<String> {
    match result {
        Ok(Resolved::Links(links)) => links.iter().map(Url::to_string).collect(),
        other => panic!("expected links, got {other:?}"),
    }
}

#[tokio::test]
async fn fixture_pages_yield_their_candidates() {
    let base = start_server(Arc::default()).await;
    let local = |path: &str| base.join(path).unwrap().to_string();
    let cases = [
        ("/video-tag", vec![local("/v/clip.webm")]),
        (
            "/sources",
            vec![
                local("/hd.mp4"),
                "https://cdn.example/sd.mp4".to_owned(),
                "http://cdn.example/song.mp3".to_owned(),
            ],
        ),
        (
            "/og",
            vec!["https://cdn.example/og.mp4".to_owned(), local("/og.m4a")],
        ),
        (
            "/json-ld",
            vec!["https://cdn.example/watch?id=7".to_owned()],
        ),
        (
            "/player",
            vec!["https://cdn.example/live/index.m3u8?token=a1".to_owned()],
        ),
        (
            "/archives",
            vec![
                local("/files/part1.ZIP"),
                local("/files/part2.rar"),
                local("/files/part3.7z"),
            ],
        ),
        (
            "/greedy",
            vec![
                "https://h.example/vod/mp4:clip.mp4/playlist.m3u8".to_owned(),
                "https://media.zip/a.mp4".to_owned(),
            ],
        ),
        (
            "/escaped",
            vec![
                "https://cdn.example/a.mp4?x=1&y=2".to_owned(),
                local("/b.webm"),
                "https://cdn.example/c.m3u8".to_owned(),
            ],
        ),
        ("/schemes", vec![local("/files/a.zip?x=1&y=2")]),
        ("/relative-base", vec![local("/mirror/dl/a.zip")]),
        ("/latin1", vec![local("/%C3%84rger.zip")]),
        (
            "/based",
            vec![
                "https://mirror.example/dl/a.zip".to_owned(),
                "https://mirror.example/b.mp3".to_owned(),
            ],
        ),
    ];
    for (path, expected) in cases {
        assert_eq!(links(scan(&base, path, 0).await), expected, "{path}");
    }
}

#[tokio::test]
async fn only_the_first_5_mib_of_a_page_are_read() {
    let base = start_server(Arc::default()).await;

    for path in ["/big", "/chunked"] {
        let found = links(scan(&base, path, 0).await);

        assert_eq!(
            found,
            [base.join("/first.zip").unwrap().to_string()],
            "{path}"
        );
    }
}

#[tokio::test]
async fn found_pages_and_empty_pages_are_not_scanned() {
    let requests = Arc::new(AtomicUsize::new(0));
    let base = start_server(Arc::clone(&requests)).await;

    let deeper = scan(&base, "/video-tag", 1).await;
    assert!(
        matches!(deeper, Err(ExtractError::Unsupported)),
        "{deeper:?}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 0);

    let empty = scan(&base, "/nothing", 0).await;
    assert!(matches!(empty, Err(ExtractError::Unsupported)), "{empty:?}");
}

/// Stands in for rd-media's probes; the pages here link no manifests.
struct NoManifests;

#[async_trait]
impl ManifestProbe for NoManifests {
    async fn variants(&self, _url: &Url) -> Result<Vec<Variant>, ExtractError> {
        Err(ExtractError::Unsupported)
    }
}

/// Stands in for the yt-dlp fallback (priority -200): one item per URL, or `Unsupported`.
struct Fallback {
    handles: bool,
}

#[async_trait]
impl Extractor for Fallback {
    fn id(&self) -> &'static str {
        "fallback"
    }

    fn patterns(&self) -> &[&'static str] {
        &["^https?://"]
    }

    fn priority(&self) -> i32 {
        -200
    }

    async fn resolve(&self, url: &Url, _ctx: &ResolveCtx) -> Result<Resolved, ExtractError> {
        if !self.handles {
            return Err(ExtractError::Unsupported);
        }
        Ok(Resolved::Items(vec![MediaItem {
            source_url: url.clone(),
            title: "from fallback".to_owned(),
            file_name: String::new(),
            size: None,
            variants: Vec::new(),
            selected: 0,
            package_hint: None,
            headers: Vec::new(),
            restricted: false,
        }]))
    }
}

fn pipeline(fallback: Option<Fallback>) -> Pipeline {
    let mut extractors: Vec<Arc<dyn Extractor>> = vec![
        Arc::new(GenericExtractor::new(
            client(),
            Arc::new(NoManifests),
            Arc::new(NoManifests),
        )),
        Arc::new(PageScanExtractor::new(client())),
    ];
    extractors.extend(fallback.map(|fallback| Arc::new(fallback) as Arc<dyn Extractor>));
    let registry = ExtractorRegistry::new(extractors.clone()).unwrap();
    Pipeline::new(
        registry,
        ExtractorRegistry::new(extractors).unwrap(),
        Arc::new(Settings::default()),
        PipelineLimits::default(),
    )
}

#[tokio::test]
async fn fallback_answers_pages_before_the_scan() {
    let base = start_server(Arc::default()).await;
    let input = base.join("/video-tag").unwrap();

    let resolution = pipeline(Some(Fallback { handles: true }))
        .resolve(input.clone())
        .await;

    assert_eq!(resolution.items.len(), 1);
    assert_eq!(resolution.items[0].source_url, input);
    assert_eq!(resolution.items[0].title, "from fallback");
}

#[tokio::test]
async fn self_linking_page_is_scanned_once_without_fallback() {
    let base = start_server(Arc::default()).await;
    for fallback in [None, Some(Fallback { handles: false })] {
        let resolution = pipeline(fallback)
            .resolve(base.join("/self").unwrap())
            .await;

        let files: Vec<&str> = resolution
            .items
            .iter()
            .map(|item| item.file_name.as_str())
            .collect();
        // `/other` is found at depth 1, so it is not scanned and its `/b.mp4` stays unknown.
        assert_eq!(files, ["a.mp4"]);
        let errors: Vec<String> = resolution
            .errors
            .iter()
            .map(|(url, error, _)| format!("{} {error}", url.path()))
            .collect();
        assert_eq!(errors, ["/other unsupported"]);
    }
}

#[tokio::test]
async fn deep_analyse_also_scans_the_pages_found_on_the_page() {
    let base = start_server(Arc::default()).await;

    let resolution = pipeline(None)
        .resolve_with_scan_depth(base.join("/self").unwrap(), 2, false)
        .await;

    let mut files: Vec<&str> = resolution
        .items
        .iter()
        .map(|item| item.file_name.as_str())
        .collect();
    files.sort_unstable();
    assert_eq!(files, ["a.mp4", "b.mp4"]);
    assert!(resolution.errors.is_empty(), "{:?}", resolution.errors);
}
