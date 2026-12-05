// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::future::join_all;
use rd_core::plugin::{ExtractError, Extractor, ExtractorRegistry, ResolveCtx};
use rd_core::{MediaItem, Resolved, Settings, Transfer, Variant};
use rd_extract::{Pipeline, PipelineLimits};
use url::Url;

type Behaviour = Box<dyn Fn(&Url) -> Result<Resolved, ExtractError> + Send + Sync>;

/// Test extractor: answers with `behaviour` after `delay`, records calls and the peak of parallel runs.
struct Fake {
    patterns: Vec<&'static str>,
    priority: i32,
    delay: Duration,
    timeout: Option<Duration>,
    behaviour: Behaviour,
    calls: Mutex<Vec<String>>,
    running: AtomicUsize,
    peak: AtomicUsize,
}

impl Fake {
    fn new(pattern: &'static str, priority: i32, behaviour: Behaviour) -> Arc<Self> {
        Self::slow(pattern, priority, Duration::ZERO, behaviour)
    }

    fn slow(
        pattern: &'static str,
        priority: i32,
        delay: Duration,
        behaviour: Behaviour,
    ) -> Arc<Self> {
        Arc::new(Self {
            patterns: vec![pattern],
            priority,
            delay,
            timeout: None,
            behaviour,
            calls: Mutex::new(Vec::new()),
            running: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Extractor for Fake {
    fn id(&self) -> &'static str {
        "fake"
    }

    fn patterns(&self) -> &[&'static str] {
        &self.patterns
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    async fn resolve(&self, url: &Url, _ctx: &ResolveCtx) -> Result<Resolved, ExtractError> {
        self.calls.lock().unwrap().push(url.to_string());
        let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(running, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        (self.behaviour)(url)
    }
}

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

fn item_for(url: &Url) -> Resolved {
    Resolved::Items(vec![MediaItem {
        source_url: url.clone(),
        title: String::new(),
        file_name: String::new(),
        size: None,
        variants: Vec::new(),
        selected: 0,
        package_hint: None,
        headers: Vec::new(),
        restricted: false,
    }])
}

fn pipeline(extractors: Vec<Arc<Fake>>, limits: PipelineLimits) -> Pipeline {
    guarded_pipeline(extractors.clone(), extractors, limits)
}

/// `guarded` stands for the same extractors built on the guarded client.
fn guarded_pipeline(
    open: Vec<Arc<Fake>>,
    guarded: Vec<Arc<Fake>>,
    limits: PipelineLimits,
) -> Pipeline {
    let registry = |extractors: Vec<Arc<Fake>>| {
        let extractors = extractors
            .into_iter()
            .map(|e| e as Arc<dyn Extractor>)
            .collect();
        ExtractorRegistry::new(extractors).unwrap()
    };
    Pipeline::new(
        registry(open),
        registry(guarded),
        Arc::new(Settings::default()),
        limits,
    )
}

fn sources(items: &[MediaItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| item.source_url.to_string())
        .collect()
}

#[tokio::test]
async fn native_extractor_wins_and_unsupported_falls_back_to_generic() {
    let native = Fake::new(
        r"^https://site\.example/",
        10,
        Box::new(|url| {
            if url.path() == "/video" {
                Ok(item_for(url))
            } else {
                Err(ExtractError::Unsupported)
            }
        }),
    );
    let generic = Fake::new("^https?://", -100, Box::new(|url| Ok(item_for(url))));
    let pipeline = pipeline(
        vec![generic.clone(), native.clone()],
        PipelineLimits::default(),
    );

    for input in [
        "https://site.example/video",
        "https://site.example/other",
        "https://else.example/x",
    ] {
        let resolution = pipeline.resolve(url(input)).await;
        assert_eq!(sources(&resolution.items), [input]);
    }

    assert_eq!(
        native.calls(),
        ["https://site.example/video", "https://site.example/other"]
    );
    assert_eq!(
        generic.calls(),
        ["https://site.example/other", "https://else.example/x"]
    );
}

#[tokio::test]
async fn url_without_extractor_is_unsupported() {
    let generic = Fake::new("^https?://", -100, Box::new(|url| Ok(item_for(url))));
    let pipeline = pipeline(vec![generic], PipelineLimits::default());

    let resolution = pipeline.resolve(url("ftp://files.example/a.zip")).await;

    assert!(resolution.items.is_empty());
    assert!(matches!(
        resolution.errors[..],
        [(_, ExtractError::Unsupported, false)]
    ));
}

#[tokio::test]
async fn links_are_followed_up_to_the_depth_limit() {
    // Every page links to the next one: /0 → /1 → /2 → ...
    let chain = Fake::new(
        "^https?://",
        0,
        Box::new(|url| {
            let n: u32 = url.path()[1..].parse().unwrap();
            Ok(Resolved::Links(vec![
                url.join(&format!("/{}", n + 1)).unwrap(),
            ]))
        }),
    );
    let limits = PipelineLimits {
        max_depth: 2,
        ..PipelineLimits::default()
    };
    let pipeline = pipeline(vec![chain.clone()], limits);

    let resolution = pipeline.resolve(url("https://a.example/0")).await;

    assert!(resolution.items.is_empty());
    assert!(
        matches!(&resolution.errors[..], [(cut, ExtractError::DepthLimit, _)] if cut.path() == "/3"),
        "{:?}",
        resolution.errors
    );
    assert_eq!(
        chain.calls(),
        [
            "https://a.example/0",
            "https://a.example/1",
            "https://a.example/2"
        ]
    );
}

#[tokio::test]
async fn link_loops_terminate_and_each_url_is_resolved_once() {
    let pages = Fake::new(
        "^https?://",
        0,
        Box::new(|url| match url.path() {
            "/a" => Ok(Resolved::Links(vec![
                url.join("/b").unwrap(),
                url.join("/a").unwrap(),
                url.join("/file").unwrap(),
            ])),
            "/b" => Ok(Resolved::Links(vec![
                url.join("/a#again").unwrap(),
                url.join("/file").unwrap(),
            ])),
            _ => Ok(item_for(url)),
        }),
    );
    let pipeline = pipeline(vec![pages.clone()], PipelineLimits::default());

    let resolution = pipeline.resolve(url("https://a.example/a")).await;

    assert_eq!(sources(&resolution.items), ["https://a.example/file"]);
    let mut calls = pages.calls();
    calls.sort();
    assert_eq!(
        calls,
        [
            "https://a.example/a",
            "https://a.example/b",
            "https://a.example/file"
        ]
    );
}

#[tokio::test]
async fn errors_of_found_links_are_reported_next_to_the_items() {
    let pages = Fake::new(
        "^https?://",
        0,
        Box::new(|url| match url.path() {
            "/page" => Ok(Resolved::Links(vec![
                url.join("/gone").unwrap(),
                url.join("/file").unwrap(),
            ])),
            "/gone" => Err(ExtractError::Offline),
            _ => Ok(item_for(url)),
        }),
    );
    let pipeline = pipeline(vec![pages], PipelineLimits::default());

    let resolution = pipeline.resolve(url("https://a.example/page")).await;

    assert_eq!(sources(&resolution.items), ["https://a.example/file"]);
    assert!(
        matches!(&resolution.errors[..], [(gone, ExtractError::Offline, true)] if gone.path() == "/gone")
    );
}

#[tokio::test]
async fn many_links_on_one_host_resolve_without_deadlock() {
    let page = Fake::new(
        "^https?://",
        0,
        Box::new(|url| {
            if url.path() == "/page" {
                Ok(Resolved::Links(
                    (0..50)
                        .map(|n| url.join(&format!("/{n}")).unwrap())
                        .collect(),
                ))
            } else {
                Ok(item_for(url))
            }
        }),
    );
    let limits = PipelineLimits {
        concurrency: 1,
        per_host: 1,
        ..PipelineLimits::default()
    };
    let pipeline = pipeline(vec![page], limits);

    let resolution = tokio::time::timeout(
        Duration::from_secs(5),
        pipeline.resolve(url("https://a.example/page")),
    )
    .await
    .unwrap();

    assert_eq!(resolution.items.len(), 50);
    assert!(resolution.errors.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_slow_extractor_times_out() {
    let slow = Fake::slow(
        "^https?://",
        0,
        Duration::from_secs(60),
        Box::new(|url| Ok(item_for(url))),
    );
    let pipeline = pipeline(vec![slow], PipelineLimits::default());
    let started = tokio::time::Instant::now();

    let resolution = pipeline.resolve(url("https://a.example/x")).await;

    assert!(matches!(
        resolution.errors[..],
        [(_, ExtractError::Network(_), false)]
    ));
    assert_eq!(started.elapsed(), Duration::from_secs(30));
}

#[tokio::test(start_paused = true)]
async fn an_extractor_can_ask_for_a_longer_timeout() {
    let mut slow = Arc::try_unwrap(Fake::slow(
        "^https?://",
        0,
        Duration::from_secs(45),
        Box::new(|url| Ok(item_for(url))),
    ))
    .ok()
    .unwrap();
    slow.timeout = Some(Duration::from_secs(60));
    let pipeline = pipeline(vec![Arc::new(slow)], PipelineLimits::default());

    let resolution = pipeline.resolve(url("https://a.example/x")).await;

    assert_eq!(resolution.items.len(), 1);
    assert!(resolution.errors.is_empty());
}

/// Sets its flag when dropped: proves the extractor's future was cancelled, not left running.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct Hanging(Arc<AtomicBool>);

#[async_trait]
impl Extractor for Hanging {
    fn id(&self) -> &'static str {
        "hanging"
    }

    fn patterns(&self) -> &[&'static str] {
        &["^https?://"]
    }

    async fn resolve(&self, _url: &Url, _ctx: &ResolveCtx) -> Result<Resolved, ExtractError> {
        let _flag = DropFlag(Arc::clone(&self.0));
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn dropping_the_resolve_future_cancels_the_extractor() {
    let dropped = Arc::new(AtomicBool::new(false));
    let registry = || ExtractorRegistry::new(vec![Arc::new(Hanging(Arc::clone(&dropped)))]);
    let pipeline = Arc::new(Pipeline::new(
        registry().unwrap(),
        registry().unwrap(),
        Arc::new(Settings::default()),
        PipelineLimits::default(),
    ));

    let task = tokio::spawn({
        let pipeline = Arc::clone(&pipeline);
        async move { pipeline.resolve(url("https://a.example/x")).await }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!dropped.load(Ordering::SeqCst));
    task.abort();
    let _ = task.await;

    assert!(dropped.load(Ordering::SeqCst));
}

async fn peak_parallel_runs(hosts: &[&str], limits: PipelineLimits) -> usize {
    let fake = Fake::slow(
        "^https?://",
        0,
        Duration::from_secs(1),
        Box::new(|url| Ok(item_for(url))),
    );
    let pipeline = pipeline(vec![fake.clone()], limits);
    let inputs = (0..12).map(|n| url(&format!("https://{}/{n}", hosts[n % hosts.len()])));

    let resolutions = join_all(inputs.map(|input| pipeline.resolve(input))).await;

    assert!(resolutions.iter().all(|r| r.items.len() == 1));
    fake.peak.load(Ordering::SeqCst)
}

#[tokio::test(start_paused = true)]
async fn concurrency_and_per_host_limits_hold() {
    let limits = PipelineLimits {
        concurrency: 3,
        per_host: 2,
        ..PipelineLimits::default()
    };
    let many_hosts: Vec<String> = (0..12).map(|n| format!("h{n}.example")).collect();
    let many_hosts: Vec<&str> = many_hosts.iter().map(String::as_str).collect();

    assert_eq!(peak_parallel_runs(&many_hosts, limits).await, 3);
    assert_eq!(peak_parallel_runs(&["one.example"], limits).await, 2);
}

#[test]
fn matching_takes_less_than_a_millisecond_per_url() {
    const PATTERNS: [&str; 6] = [
        r"^https?://(www\.)?site\.example/video/\d+",
        r"^https?://(www\.)?youtube\.com/watch\?v=[\w-]+",
        r"^https?://youtu\.be/[\w-]+",
        r"^https?://(www\.)?vimeo\.com/\d+",
        r"^https?://(www\.)?magentamusik\.de/.+",
        "^https?://",
    ];
    let extractors: Vec<Arc<dyn Extractor>> = PATTERNS
        .iter()
        .enumerate()
        .map(|(n, pattern)| {
            Fake::new(pattern, n as i32, Box::new(|url| Ok(item_for(url)))) as Arc<dyn Extractor>
        })
        .collect();
    let registry = ExtractorRegistry::new(extractors).unwrap();
    let urls: Vec<Url> = (0..10_000)
        .map(|n| {
            url(&format!(
                "https://www.youtube.com/watch?v=abc{n}&list=PL{n}#t=1"
            ))
        })
        .collect();

    let started = Instant::now();
    let matched: usize = urls.iter().map(|url| registry.matching(url).len()).sum();
    let per_url = started.elapsed() / urls.len() as u32;

    assert_eq!(matched, 2 * urls.len());
    println!("matching: {per_url:?} per URL");
    assert!(per_url < Duration::from_millis(1), "{per_url:?}");
}

fn http_item(source: &Url, download: &str) -> MediaItem {
    item_with(source, http(download))
}

fn http(download: &str) -> Transfer {
    Transfer::Http { url: url(download) }
}

fn item_with(source: &Url, transfer: Transfer) -> MediaItem {
    let Resolved::Items(mut items) = item_for(source) else {
        unreachable!()
    };
    items[0].variants.push(Variant {
        label: String::new(),
        transfer,
        height: None,
        bitrate: None,
        codecs: None,
        container: String::new(),
        size: None,
        audio_only: false,
    });
    items.remove(0)
}

fn blocked(resolution: &rd_extract::Resolution) -> Vec<String> {
    resolution
        .errors
        .iter()
        .filter(|(_, error, restricted)| matches!(error, ExtractError::LocalAddress) && *restricted)
        .map(|(url, ..)| url.to_string())
        .collect()
}

#[tokio::test]
async fn found_links_and_items_into_the_local_network_are_blocked() {
    // The public page links to a public file, a LAN file and its own LAN host; the API page hands out
    // an item that downloads from loopback.
    let scanner = Fake::new(
        r"^https://page\.example/",
        0,
        Box::new(|_| {
            Ok(Resolved::Links(vec![
                url("https://cdn.example/a.mp4"),
                url("http://192.168.1.10/b.mp4"),
                url("http://[::ffff:10.0.0.1]/c.mp4"),
            ]))
        }),
    );
    let api = Fake::new(
        r"^https://api\.example/",
        0,
        Box::new(|url| {
            Ok(Resolved::Items(vec![http_item(
                url,
                "http://127.0.0.1:9/x.mp4",
            )]))
        }),
    );
    let generic = Fake::new("^https?://", -100, Box::new(|url| Ok(item_for(url))));
    let pipeline = pipeline(
        vec![scanner, api, generic.clone()],
        PipelineLimits::default(),
    );

    let page = pipeline.resolve(url("https://page.example/")).await;
    let from_api = pipeline.resolve(url("https://api.example/video")).await;

    assert_eq!(sources(&page.items), ["https://cdn.example/a.mp4"]);
    assert_eq!(
        blocked(&page),
        ["http://192.168.1.10/b.mp4", "http://[::ffff:a00:1]/c.mp4"]
    );
    assert!(from_api.items.is_empty());
    assert_eq!(blocked(&from_api), ["http://127.0.0.1:9/x.mp4"]);
    // Blocked links are never requested.
    assert_eq!(generic.calls(), ["https://cdn.example/a.mp4"]);
}

#[tokio::test]
async fn local_urls_the_user_added_resolve_with_links_to_the_same_host() {
    let nas = Fake::new(
        r"^http://192\.168\.1\.10/$",
        0,
        Box::new(|_| {
            Ok(Resolved::Links(vec![
                url("http://192.168.1.10/movie.mkv"),
                url("http://localhost/other.mkv"),
            ]))
        }),
    );
    let generic = Fake::new(
        "^https?://",
        -100,
        Box::new(|url| Ok(Resolved::Items(vec![http_item(url, url.as_str())]))),
    );
    let pipeline = pipeline(vec![nas, generic], PipelineLimits::default());

    let direct = pipeline.resolve(url("http://127.0.0.1:8080/f.zip")).await;
    let page = pipeline.resolve(url("http://192.168.1.10/")).await;

    assert_eq!(sources(&direct.items), ["http://127.0.0.1:8080/f.zip"]);
    assert!(direct.errors.is_empty());
    assert_eq!(sources(&page.items), ["http://192.168.1.10/movie.mkv"]);
    assert_eq!(blocked(&page), ["http://localhost/other.mkv"]);
}

#[tokio::test]
async fn local_urls_inside_separate_hls_and_dash_transfers_are_blocked() {
    let api = Fake::new(
        r"^https://api\.example/",
        0,
        Box::new(|page| {
            let separate = Transfer::Separate {
                video: Box::new(http("https://cdn.example/v.mp4")),
                audio: Box::new(http("http://127.0.0.1/a.m4a")),
            };
            let hls = Transfer::Hls {
                master_or_media: url("http://10.0.0.1/master.m3u8"),
                variant_id: String::new(),
            };
            let dash = Transfer::Dash {
                mpd: url("http://[::1]/manifest.mpd"),
                video: None,
                audio: None,
            };
            Ok(Resolved::Items(vec![
                item_with(page, separate),
                item_with(page, hls),
                item_with(page, dash),
            ]))
        }),
    );
    let pipeline = pipeline(vec![api], PipelineLimits::default());

    let resolution = pipeline.resolve(url("https://api.example/video")).await;

    assert!(resolution.items.is_empty());
    assert_eq!(
        blocked(&resolution),
        [
            "http://127.0.0.1/a.m4a",
            "http://10.0.0.1/master.m3u8",
            "http://[::1]/manifest.mpd"
        ]
    );
}

#[tokio::test]
async fn found_links_resolve_on_the_guarded_registry_and_their_items_are_restricted() {
    let scanner = Fake::new(
        r"^https://page\.example/$",
        0,
        Box::new(|_| Ok(Resolved::Links(vec![url("https://page.example/b.mp4")]))),
    );
    // Hands out a manifest on another host for the page the user added.
    let api = Fake::new(
        r"^https://api\.example/",
        0,
        Box::new(|page| {
            Ok(Resolved::Items(vec![http_item(
                page,
                "https://cdn.example/v.mp4",
            )]))
        }),
    );
    let direct = |page: &Url| Ok(Resolved::Items(vec![http_item(page, page.as_str())]));
    let open = Fake::new("^https?://", -100, Box::new(direct));
    let guarded = Fake::new("^https?://", -100, Box::new(direct));
    let pipeline = guarded_pipeline(
        vec![scanner.clone(), api.clone(), open.clone()],
        vec![scanner, api, guarded.clone()],
        PipelineLimits::default(),
    );

    let page = pipeline.resolve(url("https://page.example/")).await;
    let added = pipeline.resolve(url("https://files.example/f.zip")).await;
    let from_api = pipeline.resolve(url("https://api.example/video")).await;

    // Even a link to the page's own public host is guarded: its manifest could point anywhere.
    assert_eq!(guarded.calls(), ["https://page.example/b.mp4"]);
    assert_eq!(open.calls(), ["https://files.example/f.zip"]);
    assert!(page.items[0].restricted);
    assert!(!added.items[0].restricted);
    assert!(from_api.items[0].restricted);
}

#[tokio::test]
async fn a_restricted_input_stays_restricted_and_is_blocked_when_local() {
    let direct = |page: &Url| Ok(Resolved::Items(vec![http_item(page, page.as_str())]));
    let open = Fake::new("^https?://", -100, Box::new(direct));
    let guarded = Fake::new("^https?://", -100, Box::new(direct));
    let pipeline = guarded_pipeline(
        vec![open.clone()],
        vec![guarded.clone()],
        PipelineLimits::default(),
    );

    let public = pipeline
        .resolve_with_scan_depth(url("https://cdn.example/v.mp4"), 1, true)
        .await;
    let local = pipeline
        .resolve_with_scan_depth(url("http://10.0.0.1/v.mp4"), 1, true)
        .await;

    assert_eq!(guarded.calls(), ["https://cdn.example/v.mp4"]);
    assert!(open.calls().is_empty());
    assert!(public.items[0].restricted);
    assert!(local.items.is_empty());
    assert_eq!(blocked(&local), ["http://10.0.0.1/v.mp4"]);
}

#[tokio::test]
async fn links_to_the_same_local_host_on_another_port_stay_unrestricted() {
    let nas = Fake::new(
        r"^http://192\.168\.1\.10:8080/$",
        0,
        Box::new(|_| {
            Ok(Resolved::Links(vec![url(
                "http://192.168.1.10:9000/movie.mkv",
            )]))
        }),
    );
    let direct = |page: &Url| Ok(Resolved::Items(vec![http_item(page, page.as_str())]));
    let open = Fake::new("^https?://", -100, Box::new(direct));
    let guarded = Fake::new("^https?://", -100, Box::new(direct));
    let pipeline = guarded_pipeline(
        vec![nas.clone(), open.clone()],
        vec![nas, guarded.clone()],
        PipelineLimits::default(),
    );

    let page = pipeline.resolve(url("http://192.168.1.10:8080/")).await;

    assert!(page.errors.is_empty());
    assert_eq!(open.calls(), ["http://192.168.1.10:9000/movie.mkv"]);
    assert!(guarded.calls().is_empty());
    assert!(!page.items[0].restricted);
}
