// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use rd_core::plugin::{ExtractError, Extractor, ResolveCtx};
use rd_core::{MediaItem, Resolved, Settings, Transfer};
use rd_extract::MagentaMusikExtractor;
use rd_media::hls::HlsProbe;
use tokio::net::TcpListener;
use url::Url;

const VIDEO_ID: &str = "9208205928595568917";

/// Fixtures trimmed from the live responses (2026-12-05); `{base}` becomes the server's address.
fn fixture(path: &str) -> Option<&'static str> {
    Some(match path {
        "/alestorm-live" => include_str!("fixtures/magentamusik/page.html"),
        "/collection/wacken" => include_str!("fixtures/magentamusik/collection.html"),
        "/api/9208205928595568917/Main%20Movie" => {
            include_str!("fixtures/magentamusik/player.json")
        }
        "/api/1111111111/Main%20Movie" => include_str!("fixtures/magentamusik/player-drm.json"),
        "/api/2222222222/Main%20Movie" => r#"{"$type":"player","content":{"items":[]}}"#,
        "/api/3333333333/Main%20Movie" => "<html>maintenance</html>",
        "/api/5555555555/Main%20Movie" => include_str!("fixtures/magentamusik/player-mixed.json"),
        "/media/hd" => include_str!("fixtures/magentamusik/smil-hd.xml"),
        "/media/clear" => {
            r#"<smil><body><seq><media data-src="/elsewhere.m3u8" src="{base}/drm/vod/hd/index.m3u8?drm=0&amp;x=1"><param name="subsystem" value="HLS" /></media></seq></body></smil>"#
        }
        "/media/vr" => include_str!("fixtures/magentamusik/smil-vr.xml"),
        "/vod/hd/index.m3u8" => include_str!("fixtures/magentamusik/master-hd.m3u8"),
        "/vod/vr/index.m3u8" => include_str!("fixtures/magentamusik/master-vr.m3u8"),
        "/drm/vod/hd/index.m3u8" => include_str!("fixtures/magentamusik/master-hd.m3u8"),
        path if path.starts_with("/vod/") || path.starts_with("/drm/vod/") => {
            include_str!("fixtures/magentamusik/media.m3u8")
        }
        _ => return None,
    })
}

struct Site {
    base: Url,
    requests: Arc<AtomicUsize>,
    extractor: MagentaMusikExtractor,
}

impl Site {
    async fn start() -> Self {
        let requests = Arc::new(AtomicUsize::new(0));
        let base = start_server(Arc::clone(&requests)).await;
        let client = rd_net::build_client().unwrap();
        let extractor = MagentaMusikExtractor::with_player_api(
            client.clone(),
            Arc::new(HlsProbe::new(client)),
            base.join("api/").unwrap(),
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
        match self.resolve(path).await.unwrap() {
            Resolved::Items(mut items) if items.len() == 1 => items.remove(0),
            other => panic!("expected one item, got {other:?}"),
        }
    }
}

async fn start_server(requests: Arc<AtomicUsize>) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let root = Url::parse(&format!("{base}/")).unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (requests, base) = (Arc::clone(&requests), base.clone());
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    requests.fetch_add(1, Ordering::SeqCst);
                    let response = match fixture(request.uri().path()) {
                        Some(body) => {
                            Response::new(Full::new(Bytes::from(body.replace("{base}", &base))))
                        }
                        None => Response::builder()
                            .status(404)
                            .body(Full::new(Bytes::new()))
                            .unwrap(),
                    };
                    async move { Ok::<_, Infallible>(response) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    root
}

fn labels(item: &MediaItem) -> Vec<&str> {
    item.variants.iter().map(|v| v.label.as_str()).collect()
}

#[tokio::test]
async fn page_without_id_in_url_gives_hls_variants_with_vr_last() {
    let site = Site::start().await;

    let item = site.item("/alestorm-live").await;

    assert_eq!(item.title, "ALESTORM: W:O:A 2026");
    assert_eq!(item.package_hint.as_deref(), Some("ALESTORM: W:O:A 2026"));
    assert_eq!(item.file_name, "ALESTORM_ W_O_A 2026.mp4");
    assert_eq!(item.selected, 0);
    assert_eq!(labels(&item), ["1080p", "270p", "VR 2160p"]);
    let master = site
        .base
        .join("vod/hd/index.m3u8?yospace=true&x=1")
        .unwrap();
    assert_eq!(
        item.variants[0].transfer,
        Transfer::Hls {
            master_or_media: master,
            variant_id: "9000/index.m3u8".to_owned(),
        }
    );
}

#[tokio::test]
async fn id_in_url_skips_the_page() {
    let site = Site::start().await;

    let item = site.item(&format!("/alestorm-woa-2026-{VIDEO_ID}")).await;

    assert_eq!(labels(&item), ["1080p", "270p", "VR 2160p"]);
    // API, 2 SMILs, 2 masters, 3 media playlists: no page request.
    assert_eq!(site.requests.load(Ordering::SeqCst), 8);
}

#[tokio::test]
async fn page_without_player_is_left_to_other_extractors() {
    let site = Site::start().await;

    let result = site.resolve("/collection/wacken").await;

    assert!(
        matches!(result, Err(ExtractError::Unsupported)),
        "{result:?}"
    );
}

#[tokio::test]
async fn drm_marker_in_player_answer_is_refused() {
    let site = Site::start().await;

    let result = site.resolve("/protected-1111111111").await;

    assert!(
        matches!(&result, Err(ExtractError::Drm { scheme }) if scheme == "widevine"),
        "{result:?}"
    );
}

/// A Widevine DASH stream, a broken VR stream and a clear HLS stream whose URLs contain "drm".
#[tokio::test]
async fn clear_hls_stream_wins_over_drm_and_broken_vr_streams() {
    let site = Site::start().await;

    let item = site.item("/mixed-5555555555").await;

    assert_eq!(labels(&item), ["1080p", "270p"]);
}

#[tokio::test]
async fn unexpected_api_answers_name_an_api_change() {
    let site = Site::start().await;

    for path in ["/changed-2222222222", "/maintenance-3333333333"] {
        let result = site.resolve(path).await;
        assert!(
            matches!(&result, Err(ExtractError::Parse(message)) if message.contains("MagentaMusik changed its API")),
            "{path}: {result:?}"
        );
    }
}

#[tokio::test]
async fn unknown_video_is_offline() {
    let site = Site::start().await;

    let result = site.resolve("/gone-4444444444").await;

    assert!(matches!(result, Err(ExtractError::Offline)), "{result:?}");
}

/// Manual check against the real site (spec 03 T15): `cargo test -p rd-extract --test magentamusik -- --ignored`.
#[tokio::test]
#[ignore = "needs the live magentamusik.de"]
async fn live_concert_page() {
    let client = rd_net::build_client().unwrap();
    let extractor =
        MagentaMusikExtractor::new(client.clone(), Arc::new(HlsProbe::new(client))).unwrap();
    let url = Url::parse(&format!(
        "https://www.magentamusik.de/alestorm-woa-2026-{VIDEO_ID}"
    ))
    .unwrap();
    let ctx = ResolveCtx {
        settings: Arc::new(Settings::default()),
        depth: 0,
        scan_depth: 1,
    };

    let resolved = extractor.resolve(&url, &ctx).await.unwrap();

    println!("{resolved:#?}");
    assert!(matches!(resolved, Resolved::Items(items) if !items[0].variants.is_empty()));
}
