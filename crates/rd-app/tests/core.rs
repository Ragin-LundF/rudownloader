// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rd_app::core::{Command, Core, CoreConfig, Event, LinkView, Plugins, Snapshot, build_core};
use rd_core::plugin::{
    DownloadCtx, DownloadError, DownloadOutcome, Downloader, ExtractError, Extractor, Finished,
    PostProcessError, PostProcessor, ResolveCtx,
};
use rd_core::{
    FinishedCleanup, Link, LinkId, LinkStatus, MediaItem, Package, PackageId, PackageList,
    Resolved, Settings, Transfer, Variant,
};
use tokio::net::TcpListener;
use url::Url;

const MIB: usize = 1024 * 1024;

/// Serves files with range support and records the start of every requested range.
struct Server {
    base: Url,
    range_starts: Arc<Mutex<Vec<usize>>>,
}

impl Server {
    fn url(&self, path: &str) -> Url {
        self.base.join(path).unwrap()
    }

    fn take_range_starts(&self) -> Vec<usize> {
        std::mem::take(&mut *self.range_starts.lock().unwrap())
    }
}

async fn serve(files: &[(&str, &[u8])]) -> Server {
    let files: Arc<HashMap<String, Bytes>> = Arc::new(
        files
            .iter()
            .map(|(path, data)| ((*path).to_owned(), Bytes::copy_from_slice(data)))
            .collect(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let range_starts = Arc::new(Mutex::new(Vec::new()));
    let starts = Arc::clone(&range_starts);
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (files, starts) = (Arc::clone(&files), Arc::clone(&starts));
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let response = respond(&files, &starts, &request);
                    async move { Ok::<_, Infallible>(response) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Server { base, range_starts }
}

fn respond(
    files: &HashMap<String, Bytes>,
    starts: &Mutex<Vec<usize>>,
    request: &Request<Incoming>,
) -> Response<Full<Bytes>> {
    let Some(data) = files.get(request.uri().path()) else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Full::default())
            .unwrap();
    };
    let builder = Response::builder()
        .header("content-type", "application/octet-stream")
        .header("accept-ranges", "bytes")
        .header("etag", "\"v1\"");
    let range = request
        .headers()
        .get("range")
        .and_then(|value| value.to_str().ok()?.strip_prefix("bytes=")?.split_once('-'));
    let Some((start, end)) = range else {
        return builder.body(Full::new(data.clone())).unwrap();
    };
    let start: usize = start.parse().unwrap();
    let end: usize = end.parse().unwrap_or(data.len() - 1);
    starts.lock().unwrap().push(start);
    builder
        .status(StatusCode::PARTIAL_CONTENT)
        .header(
            "content-range",
            format!("bytes {start}-{end}/{}", data.len()),
        )
        .body(Full::new(data.slice(start..=end)))
        .unwrap()
}

fn data(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i % 251) as u8 ^ (i / 251) as u8 ^ seed)
        .collect()
}

fn config(dir: &Path) -> CoreConfig {
    // Nothing listens on port 9: the daily yt-dlp release check fails at once, never reaching GitHub.
    let nowhere = Url::parse("http://127.0.0.1:9/").unwrap();
    CoreConfig {
        cnl_port: 0,
        releases: rd_ytdlp::Releases::new(nowhere.clone(), nowhere),
        ..CoreConfig::in_dir(dir)
    }
}

/// Writes test settings (download folder in `dir`, no Click'n'Load, no yt-dlp) and returns the config.
fn setup(dir: &Path, change: impl FnOnce(&mut Settings)) -> CoreConfig {
    let mut settings = Settings {
        download_folder: downloads(dir),
        click_n_load: false,
        ytdlp_enabled: false,
        ..Settings::default()
    };
    change(&mut settings);
    let config = config(dir);
    rd_store::save_settings(&config.settings_file, &settings).unwrap();
    config
}

fn downloads(dir: &Path) -> PathBuf {
    dir.join("downloads")
}

async fn wait_for(core: &Core, what: &str, done: impl Fn(&Snapshot) -> bool) -> Arc<Snapshot> {
    let mut snapshots = core.watch();
    let waited = tokio::time::timeout(
        Duration::from_secs(30),
        snapshots.wait_for(|snapshot| done(snapshot)),
    )
    .await;
    match waited {
        Ok(Ok(snapshot)) => Arc::clone(&snapshot),
        _ => panic!("timed out waiting for {what}: {:#?}", core.snapshot()),
    }
}

/// The first snapshot the core published (the handle starts with an empty default).
async fn first_snapshot(core: &Core) -> Arc<Snapshot> {
    let mut snapshots = core.watch();
    tokio::time::timeout(Duration::from_secs(10), snapshots.changed())
        .await
        .unwrap()
        .unwrap();
    Arc::clone(&snapshots.borrow())
}

async fn next_event(core: &mut Core) -> Event {
    tokio::time::timeout(Duration::from_secs(10), core.next_event())
        .await
        .unwrap()
        .unwrap()
}

fn links(snapshot: &Snapshot) -> Vec<&LinkView> {
    snapshot
        .packages
        .iter()
        .flat_map(|package| &package.links)
        .collect()
}

fn link<'a>(snapshot: &'a Snapshot, file_name: &str) -> &'a LinkView {
    links(snapshot)
        .into_iter()
        .find(|link| link.file_name == file_name)
        .unwrap()
}

fn all_finished(snapshot: &Snapshot, count: usize) -> bool {
    let links = links(snapshot);
    links.len() == count && links.iter().all(|link| link.status == LinkStatus::Finished)
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Adds the URLs, waits until `count` links are checked and starts their package.
async fn add_and_start(core: &Core, urls: &[Url], count: usize) {
    let text = urls.iter().map(Url::as_str).collect::<Vec<_>>().join(" , ");
    core.send(Command::AddText {
        text,
        deep_analyse: false,
    });
    let checked = wait_for(core, "checked links", |s| links(s).len() == count).await;
    core.send(Command::StartPending {
        packages: checked.packages.iter().map(|package| package.id).collect(),
        paused: false,
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn added_text_is_resolved_downloaded_and_reloaded_after_restart() {
    let (a, b) = (data(3 * MIB, 1), data(1000, 2));
    let server = serve(&[("/files/a.bin", &a), ("/files/b.bin", &b)]).await;
    let dir = tempfile::tempdir().unwrap();
    let mut core = build_core(setup(dir.path(), |_| {})).await.unwrap();

    core.send(Command::AddText {
        text: format!(
            "Get {} and {}.",
            server.url("/files/a.bin"),
            server.url("/files/b.bin")
        ),
        deep_analyse: false,
    });
    let checked = wait_for(&core, "checked links", |s| links(s).len() == 2).await;
    let package = &checked.packages[0];
    assert_eq!(checked.packages.len(), 1);
    assert_eq!(package.list, PackageList::AddLinks);
    assert_eq!(package.name, "127.0.0.1");
    assert!(
        links(&checked)
            .iter()
            .all(|l| l.status == LinkStatus::Online)
    );

    core.send(Command::AddText {
        text: server.url("/files/a.bin#again").to_string(),
        deep_analyse: false,
    });
    assert_eq!(
        next_event(&mut core).await,
        Event::Duplicates(vec![server.url("/files/a.bin#again")])
    );

    core.send(Command::StartPending {
        packages: vec![package.id],
        paused: false,
    });
    let finished = wait_for(&core, "finished downloads", |s| all_finished(s, 2)).await;
    let folder = downloads(dir.path()).join("127.0.0.1");
    assert_eq!(names_in(&folder), ["a.bin", "b.bin"]);
    assert_eq!(std::fs::read(folder.join("a.bin")).unwrap(), a);
    assert_eq!(std::fs::read(folder.join("b.bin")).unwrap(), b);
    let a_view = link(&finished, "a.bin");
    assert_eq!(a_view.final_path.as_deref(), Some(&*folder.join("a.bin")));
    assert_eq!(
        (a_view.downloaded, a_view.total),
        (a.len() as u64, Some(a.len() as u64))
    );
    core.shutdown().await;

    let core = build_core(config(dir.path())).await.unwrap();
    let reloaded = first_snapshot(&core).await;
    assert_eq!(reloaded.packages, finished.packages);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn download_stopped_by_a_restart_resumes_where_it_was() {
    let file = data(3 * MIB, 3);
    let server = serve(&[("/big.bin", &file)]).await;
    let dir = tempfile::tempdir().unwrap();
    // One connection: a fresh download asks only for `bytes=0-`, so a later range start proves the resume.
    let settings = setup(dir.path(), |settings| {
        settings.chunks_per_download = 1;
        settings.speed_limit_enabled = true;
        settings.speed_limit_bytes_per_sec = MIB as u64;
    });
    let core = build_core(settings).await.unwrap();

    add_and_start(&core, &[server.url("/big.bin")], 1).await;
    wait_for(&core, "a third downloaded", |s| {
        links(s).first().is_some_and(|l| l.downloaded >= MIB as u64)
    })
    .await;
    core.shutdown().await;
    assert!(server.take_range_starts().iter().all(|&start| start == 0));

    let core = build_core(config(dir.path())).await.unwrap();
    wait_for(&core, "resumed download", |s| all_finished(s, 1)).await;

    assert!(
        server.take_range_starts().iter().any(|&start| start >= MIB),
        "no resumed range request"
    );
    assert_eq!(names_in(&downloads(dir.path())), ["big.bin"]);
    assert_eq!(
        std::fs::read(downloads(dir.path()).join("big.bin")).unwrap(),
        file
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remove_keeps_finished_files_and_delete_removes_them_with_work_data() {
    let (a, b, slow) = (data(1000, 4), data(1000, 5), data(4 * MIB, 6));
    let server = serve(&[("/a.bin", &a), ("/b.bin", &b), ("/slow.bin", &slow)]).await;
    let dir = tempfile::tempdir().unwrap();
    let settings = setup(dir.path(), |settings| {
        settings.speed_limit_enabled = true;
        settings.speed_limit_bytes_per_sec = MIB as u64;
    });
    let core = build_core(settings).await.unwrap();
    let urls = ["/a.bin", "/b.bin", "/slow.bin"].map(|path| server.url(path));

    add_and_start(&core, &urls, 3).await;
    let running = wait_for(&core, "two finished, one running", |s| {
        links(s).len() == 3
            && link(s, "a.bin").status == LinkStatus::Finished
            && link(s, "b.bin").status == LinkStatus::Finished
            && link(s, "slow.bin").downloaded > 0
    })
    .await;
    let folder = downloads(dir.path()).join("127.0.0.1");
    assert!(folder.join("slow.bin.part").exists());

    core.send(Command::Remove {
        links: vec![link(&running, "a.bin").id],
        delete_files: false,
    });
    core.send(Command::Remove {
        links: vec![link(&running, "b.bin").id, link(&running, "slow.bin").id],
        delete_files: true,
    });
    wait_for(&core, "removed entries", |s| s.packages.is_empty()).await;

    assert_eq!(names_in(&folder), ["a.bin"]);
    core.shutdown().await;
    let core = build_core(config(dir.path())).await.unwrap();
    let reloaded = first_snapshot(&core).await;
    assert!(reloaded.packages.is_empty(), "{reloaded:?}");
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn click_n_load_links_wait_on_the_add_links_page() {
    let file = data(1000, 7);
    let server = serve(&[("/cnl.bin", &file)]).await;
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(setup(dir.path(), |s| s.click_n_load = true))
        .await
        .unwrap();
    let addr = wait_for(&core, "Click'n'Load server", |s| s.cnl_addr.is_some())
        .await
        .cnl_addr
        .unwrap();

    let request = Url::parse_with_params(
        &format!("http://{addr}/flash/add"),
        [
            ("urls", server.url("/cnl.bin").as_str()),
            ("package", "../My Pack"),
        ],
    )
    .unwrap();
    let response = rd_net::build_client()
        .unwrap()
        .get(request)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());

    // A start would happen in the same step that adds the link, so this snapshot already shows it.
    let added = wait_for(&core, "Click'n'Load link", |s| links(s).len() == 1).await;
    assert_eq!(added.packages[0].name, "_My Pack");
    assert_eq!(added.packages[0].list, PackageList::AddLinks);
    assert_eq!(links(&added)[0].status, LinkStatus::Online);
    assert!(!downloads(dir.path()).exists());
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn click_n_load_port_in_use_is_reported() {
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = CoreConfig {
        cnl_port: blocker.local_addr().unwrap().port(),
        ..setup(dir.path(), |s| s.click_n_load = true)
    };

    let mut core = build_core(config).await.unwrap();

    assert!(matches!(
        next_event(&mut core).await,
        Event::CnlUnavailable(_)
    ));
    core.shutdown().await;
}

// Extension-point proof (03 "Extension points"): a new protocol, site and post-step registered through
// the composition root only.

type Resolve = Box<dyn Fn(&Url) -> Result<Resolved, ExtractError> + Send + Sync>;

/// Resolves URLs matching `pattern` with `resolve`.
struct StubExtractor {
    patterns: [&'static str; 1],
    resolve: Resolve,
}

fn extractor(
    pattern: &'static str,
    resolve: impl Fn(&Url) -> Result<Resolved, ExtractError> + Send + Sync + 'static,
) -> Arc<dyn Extractor> {
    Arc::new(StubExtractor {
        patterns: [pattern],
        resolve: Box::new(resolve),
    })
}

#[async_trait]
impl Extractor for StubExtractor {
    fn id(&self) -> &'static str {
        self.patterns[0]
    }

    fn patterns(&self) -> &[&'static str] {
        &self.patterns
    }

    async fn resolve(&self, url: &Url, _ctx: &ResolveCtx) -> Result<Resolved, ExtractError> {
        (self.resolve)(url)
    }
}

/// An item downloaded by the stub downloader of `protocol`.
fn stub_item(source: &str, file_name: &str, protocol: &str) -> MediaItem {
    MediaItem {
        source_url: Url::parse(source).unwrap(),
        title: file_name.to_owned(),
        file_name: file_name.to_owned(),
        size: Some(5),
        variants: vec![Variant {
            label: "only".to_owned(),
            transfer: Transfer::Other {
                protocol: protocol.to_owned(),
                data: serde_json::Map::new(),
            },
            height: None,
            bitrate: None,
            codecs: None,
            container: "txt".to_owned(),
            size: Some(5),
            audio_only: false,
        }],
        selected: 0,
        package_hint: None,
        headers: Vec::new(),
        restricted: false,
    }
}

#[derive(Clone, Copy)]
enum Behaviour {
    /// Writes `hello` and completes.
    Write,
    /// Reports the target as an existing file the policy skipped.
    Skip,
    /// Never finishes.
    Block,
    /// Serves 7 bytes: fails with `SizeChanged` unless 7 bytes are expected, then writes `hello!!`.
    Resized,
}

/// A downloader for a made-up protocol; records the part paths it is asked to clean up.
struct StubDownloader {
    protocol: &'static str,
    behaviour: Behaviour,
    cleaned: Arc<Mutex<Vec<PathBuf>>>,
}

fn downloader(protocol: &'static str, behaviour: Behaviour) -> Arc<StubDownloader> {
    Arc::new(StubDownloader {
        protocol,
        behaviour,
        cleaned: Arc::default(),
    })
}

#[async_trait]
impl Downloader for StubDownloader {
    fn protocol(&self) -> &'static str {
        self.protocol
    }

    async fn download(
        &self,
        _transfer: &Transfer,
        ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError> {
        let path = ctx.part_path.with_extension("");
        match self.behaviour {
            Behaviour::Write => {
                tokio::fs::write(&path, b"hello").await?;
                Ok(DownloadOutcome::Completed { path })
            }
            Behaviour::Skip => Ok(DownloadOutcome::Skipped { path }),
            Behaviour::Block => std::future::pending().await,
            Behaviour::Resized => match ctx.expected_size {
                Some(7) => {
                    tokio::fs::write(&path, b"hello!!").await?;
                    Ok(DownloadOutcome::Completed { path })
                }
                expected => Err(DownloadError::SizeChanged {
                    expected: expected.unwrap_or_default(),
                    got: 7,
                }),
            },
        }
    }

    fn cleanup(&self, part_path: &Path) {
        self.cleaned.lock().unwrap().push(part_path.to_owned());
    }
}

type Run = (PackageId, Vec<PathBuf>);

/// Records every finished package with its finished files; `block` never returns afterwards.
#[derive(Default)]
struct Recorder {
    packages: Arc<Mutex<Vec<Run>>>,
    block: bool,
}

impl Recorder {
    fn runs(&self) -> Vec<Run> {
        self.packages.lock().unwrap().clone()
    }
}

#[async_trait]
impl PostProcessor for Recorder {
    fn id(&self) -> &'static str {
        "recorder"
    }

    async fn run(&self, finished: &Finished<'_>) -> Result<(), PostProcessError> {
        if let Finished::Package(package) = finished {
            let files = package.links.iter().filter_map(|l| l.final_path.clone());
            self.packages
                .lock()
                .unwrap()
                .push((package.id, files.collect()));
            if self.block {
                std::future::pending::<()>().await;
            }
        }
        Ok(())
    }
}

/// Test settings plus the given plugins.
fn with_plugins(dir: &Path, plugins: Plugins) -> CoreConfig {
    CoreConfig {
        plugins,
        ..setup(dir, |_| {})
    }
}

fn dummy_extractor() -> Arc<dyn Extractor> {
    extractor(r"^https://dummy\.example/", |url| {
        Ok(Resolved::Items(vec![stub_item(
            url.as_str(),
            "hello.txt",
            "dummy",
        )]))
    })
}

fn post_processed(dir: &Path) -> HashSet<PackageId> {
    rd_store::Store::open(&config(dir).database)
        .unwrap()
        .post_processed()
        .unwrap()
}

async fn wait_until(what: &str, done: impl Fn() -> bool) {
    let waited = tokio::time::timeout(Duration::from_secs(10), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plugins_registered_in_the_composition_root_run_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let config = with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![dummy_extractor()],
            downloaders: vec![downloader("dummy", Behaviour::Write)],
            post_processors: vec![recorder.clone()],
        },
    );
    let mut core = build_core(config).await.unwrap();

    add_and_start(&core, &[Url::parse("https://dummy.example/x").unwrap()], 1).await;
    let finished = wait_for(&core, "dummy download", |s| all_finished(s, 1)).await;

    let package = finished.packages[0].id;
    assert_eq!(next_event(&mut core).await, Event::PackageFinished(package));
    // A single-file package goes into the download folder itself (UI-Q6).
    let file = downloads(dir.path()).join("hello.txt");
    assert_eq!(std::fs::read(&file).unwrap(), b"hello");
    assert_eq!(recorder.runs(), [(package, vec![file])]);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_reached_twice_is_added_once_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    let same = "https://files.example/same.txt";
    let pages = extractor(r"^https://pages\.example/", move |_| {
        Ok(Resolved::Items(vec![stub_item(same, "same.txt", "dummy")]))
    });
    let config = with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![pages],
            ..Plugins::default()
        },
    );
    let mut core = build_core(config).await.unwrap();
    let repaints = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&repaints);
    core.set_repaint_callback(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    });
    let duplicate = Event::Duplicates(vec![Url::parse(same).unwrap()]);

    core.send(Command::AddText {
        text: "https://pages.example/1 https://pages.example/2".to_owned(),
        deep_analyse: false,
    });
    assert_eq!(next_event(&mut core).await, duplicate);
    core.send(Command::AddText {
        text: "https://pages.example/1".to_owned(),
        deep_analyse: false,
    });
    assert_eq!(next_event(&mut core).await, duplicate);

    let settled = wait_for(&core, "resolving done", |s| {
        s.resolving.is_empty() && !s.packages.is_empty()
    })
    .await;
    assert_eq!(links(&settled).len(), 1);
    assert!(repaints.load(Ordering::Relaxed) > 0);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_the_last_unfinished_link_completes_the_package_once() {
    let dir = tempfile::tempdir().unwrap();
    let pack = extractor(r"^https://pack\.example/", |_| {
        let mut items = vec![
            stub_item("https://pack.example/done.txt", "done.txt", "dummy"),
            stub_item("https://pack.example/stuck.bin", "stuck.bin", "block"),
        ];
        for item in &mut items {
            item.package_hint = Some("Pack".to_owned());
        }
        Ok(Resolved::Items(items))
    });
    let blocking = downloader("block", Behaviour::Block);
    let recorder = Arc::new(Recorder::default());
    let config = with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![pack],
            downloaders: vec![downloader("dummy", Behaviour::Write), blocking.clone()],
            post_processors: vec![recorder.clone()],
        },
    );
    let mut core = build_core(config).await.unwrap();

    add_and_start(&core, &[Url::parse("https://pack.example/").unwrap()], 2).await;
    let running = wait_for(&core, "one finished", |s| {
        link(s, "done.txt").status == LinkStatus::Finished
            && link(s, "stuck.bin").status == LinkStatus::Running
    })
    .await;
    assert!(recorder.runs().is_empty());
    core.send(Command::Remove {
        links: vec![link(&running, "stuck.bin").id],
        delete_files: false,
    });

    let package = running.packages[0].id;
    assert_eq!(next_event(&mut core).await, Event::PackageFinished(package));
    let folder = downloads(dir.path()).join("Pack");
    assert_eq!(recorder.runs(), [(package, vec![folder.join("done.txt")])]);
    assert_eq!(
        *blocking.cleaned.lock().unwrap(),
        [folder.join("stuck.bin.part")]
    );
    core.shutdown().await;
    assert_eq!(post_processed(dir.path()), HashSet::from([package]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_processing_cut_off_by_a_restart_runs_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = |recorder: Arc<Recorder>| Plugins {
        extractors: vec![dummy_extractor()],
        downloaders: vec![downloader("dummy", Behaviour::Write)],
        post_processors: vec![recorder],
    };
    let stuck = Arc::new(Recorder {
        block: true,
        ..Recorder::default()
    });
    let config = with_plugins(dir.path(), plugins(stuck.clone()));
    let core = build_core(config).await.unwrap();
    add_and_start(&core, &[Url::parse("https://dummy.example/x").unwrap()], 1).await;
    wait_until("post-processing started", || !stuck.runs().is_empty()).await;
    core.shutdown().await;
    assert!(post_processed(dir.path()).is_empty());

    let recorder = Arc::new(Recorder::default());
    let mut core = build_core(with_plugins(dir.path(), plugins(recorder.clone())))
        .await
        .unwrap();
    let Event::PackageFinished(package) = next_event(&mut core).await else {
        panic!("post-processing did not run again");
    };
    assert_eq!(recorder.runs().len(), 1);
    core.shutdown().await;

    assert_eq!(post_processed(dir.path()), HashSet::from([package]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skipped_existing_file_is_neither_post_processed_nor_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let mine = downloads(dir.path()).join("hello.txt");
    std::fs::create_dir_all(downloads(dir.path())).unwrap();
    std::fs::write(&mine, b"mine").unwrap();
    let recorder = Arc::new(Recorder::default());
    let config = with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![dummy_extractor()],
            downloaders: vec![downloader("dummy", Behaviour::Skip)],
            post_processors: vec![recorder.clone()],
        },
    );
    let mut core = build_core(config).await.unwrap();

    add_and_start(&core, &[Url::parse("https://dummy.example/x").unwrap()], 1).await;
    let finished = wait_for(&core, "skipped download", |s| all_finished(s, 1)).await;
    let package = finished.packages[0].id;
    assert_eq!(next_event(&mut core).await, Event::PackageFinished(package));
    assert_eq!(links(&finished)[0].final_path, None);
    assert_eq!(recorder.runs(), [(package, vec![])]);

    core.send(Command::Remove {
        links: vec![links(&finished)[0].id],
        delete_files: true,
    });
    wait_for(&core, "removed entry", |s| s.packages.is_empty()).await;
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_download_that_changed_size_succeeds_on_retry_and_keeps_the_new_size() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = Plugins {
        extractors: vec![dummy_extractor()],
        downloaders: vec![downloader("dummy", Behaviour::Resized)],
        post_processors: vec![],
    };
    let core = build_core(with_plugins(dir.path(), plugins)).await.unwrap();

    add_and_start(&core, &[Url::parse("https://dummy.example/x").unwrap()], 1).await;
    let failed = wait_for(&core, "size change", |s| {
        matches!(links(s)[0].status, LinkStatus::Failed { .. })
    })
    .await;
    core.send(Command::Start(vec![links(&failed)[0].id]));
    wait_for(&core, "retried download", |s| all_finished(s, 1)).await;
    core.shutdown().await;

    let stored = rd_store::Store::open(&config(dir.path()).database)
        .unwrap()
        .load_packages()
        .unwrap();
    let item = &stored[0].links[0].item;
    assert_eq!(item.size, Some(7));
    assert_eq!(item.variants[0].size, Some(7));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn links_that_failed_while_being_checked_are_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let broken = extractor(r"^https://broken\.example/", |_| {
        Err(ExtractError::Network("down".to_owned()))
    });
    let config = with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![broken, dummy_extractor()],
            downloaders: vec![downloader("dummy", Behaviour::Write)],
            ..Plugins::default()
        },
    );
    let core = build_core(config).await.unwrap();
    let failed = LinkStatus::Failed {
        reason: "network error: down".to_owned(),
    };

    add_and_start(
        &core,
        &[Url::parse("https://broken.example/f.bin").unwrap()],
        1,
    )
    .await;
    let id = links(&core.snapshot())[0].id;
    core.send(Command::Start(vec![id]));
    core.send(Command::ForceStart(id));
    // Commands run in order: once this one shows, the starts above were handled.
    core.send(Command::AddText {
        text: "https://dummy.example/marker".to_owned(),
        deep_analyse: false,
    });

    let later = wait_for(&core, "marker link", |s| links(s).len() == 2).await;
    assert_eq!(link(&later, "f.bin").status, failed);
    // Start left it on Add links: nothing to download.
    assert!(
        later
            .packages
            .iter()
            .all(|p| p.list == PackageList::AddLinks)
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn package_folder_counts_only_downloadable_links() {
    let (a, b) = (data(1000, 8), data(1000, 9));
    let server = serve(&[("/a.bin", &a), ("/b.bin", &b)]).await;
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(setup(dir.path(), |_| {})).await.unwrap();
    let root = downloads(dir.path());
    let folder_of = |s: &Snapshot| s.packages.first().map(|p| p.folder.clone());

    core.send(Command::AddText {
        text: format!("{} {}", server.url("/a.bin"), server.url("/missing.bin")),
        deep_analyse: false,
    });
    let one_online = wait_for(&core, "two checked", |s| links(s).len() == 2).await;
    assert_eq!(link(&one_online, "missing.bin").status, LinkStatus::Offline);
    assert_eq!(folder_of(&one_online), Some(root.clone()));

    core.send(Command::AddText {
        text: server.url("/b.bin").to_string(),
        deep_analyse: false,
    });
    let two_online = wait_for(&core, "three checked", |s| links(s).len() == 3).await;
    assert_eq!(folder_of(&two_online), Some(root.join("127.0.0.1")));

    core.send(Command::Remove {
        links: vec![link(&two_online, "b.bin").id],
        delete_files: false,
    });
    let left = wait_for(&core, "b removed", |s| links(s).len() == 2).await;
    assert_eq!(folder_of(&left), Some(root.clone()));

    core.send(Command::StartPending {
        packages: vec![left.packages[0].id],
        paused: false,
    });
    wait_for(&core, "a finished", |s| {
        link(s, "a.bin").status == LinkStatus::Finished
    })
    .await;
    assert_eq!(std::fs::read(root.join("a.bin")).unwrap(), a);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unstarted_add_links_packages_survive_a_restart() {
    let file = data(1000, 10);
    let server = serve(&[("/wait.bin", &file)]).await;
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(setup(dir.path(), |_| {})).await.unwrap();

    core.send(Command::AddText {
        text: server.url("/wait.bin").to_string(),
        deep_analyse: false,
    });
    let checked = wait_for(&core, "checked link", |s| links(s).len() == 1).await;
    core.shutdown().await;

    let core = build_core(config(dir.path())).await.unwrap();
    let reloaded = first_snapshot(&core).await;
    assert_eq!(reloaded.packages, checked.packages);
    assert_eq!(reloaded.packages[0].list, PackageList::AddLinks);
    core.shutdown().await;
}

/// Slow downloads: 3 MiB each at 1 MiB/s in total, one connection each.
fn slow(dir: &Path, change: impl FnOnce(&mut Settings)) -> CoreConfig {
    setup(dir, |settings| {
        settings.chunks_per_download = 1;
        settings.speed_limit_enabled = true;
        settings.speed_limit_bytes_per_sec = MIB as u64;
        change(settings);
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_download_stays_paused_after_a_restart_and_resumes_on_start() {
    let file = data(3 * MIB, 11);
    let server = serve(&[("/pause.bin", &file)]).await;
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(slow(dir.path(), |_| {})).await.unwrap();

    add_and_start(&core, &[server.url("/pause.bin")], 1).await;
    let running = wait_for(&core, "some bytes", |s| {
        links(s).first().is_some_and(|l| l.downloaded > 0)
    })
    .await;
    core.send(Command::Pause(vec![links(&running)[0].id]));
    wait_for(&core, "paused", |s| {
        links(s)[0].status == LinkStatus::Paused
    })
    .await;
    core.shutdown().await;

    let core = build_core(config(dir.path())).await.unwrap();
    let reloaded = first_snapshot(&core).await;
    let paused = links(&reloaded)[0];
    assert_eq!(paused.status, LinkStatus::Paused);
    assert!(paused.downloaded > 0, "{paused:?}");
    server.take_range_starts();

    core.send(Command::Start(vec![paused.id]));
    wait_for(&core, "resumed download", |s| all_finished(s, 1)).await;
    // The probe asks for `bytes=0-`; the resumed chunk starts where the pause left off.
    assert!(server.take_range_starts().iter().any(|&start| start > 0));
    assert_eq!(
        std::fs::read(downloads(dir.path()).join("pause.bin")).unwrap(),
        file
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn force_start_and_new_limits_start_queued_downloads() {
    let files = [data(3 * MIB, 12), data(3 * MIB, 13), data(3 * MIB, 14)];
    let server = serve(&[
        ("/1.bin", &files[0]),
        ("/2.bin", &files[1]),
        ("/3.bin", &files[2]),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(slow(dir.path(), |settings| {
        settings.max_parallel_downloads = 1;
        settings.max_downloads_per_host = 1;
    }))
    .await
    .unwrap();
    let with_status = |s: &Snapshot, status: LinkStatus| -> Vec<LinkId> {
        links(s)
            .iter()
            .filter(|l| l.status == status)
            .map(|l| l.id)
            .collect()
    };
    let count = |s: &Snapshot, status: LinkStatus| with_status(s, status).len();

    add_and_start(
        &core,
        &["/1.bin", "/2.bin", "/3.bin"].map(|p| server.url(p)),
        3,
    )
    .await;
    let one = wait_for(&core, "one running, two queued", |s| {
        count(s, LinkStatus::Running) == 1 && count(s, LinkStatus::Queued) == 2
    })
    .await;
    let queued = with_status(&one, LinkStatus::Queued);

    core.send(Command::ForceStart(queued[0]));
    wait_for(&core, "forced one running", |s| {
        with_status(s, LinkStatus::Running).contains(&queued[0])
            && with_status(s, LinkStatus::Queued) == [queued[1]]
    })
    .await;

    core.send(Command::SetLimits {
        max_parallel: 3,
        max_per_host: 3,
    });
    wait_for(&core, "all running", |s| count(s, LinkStatus::Running) == 3).await;
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_settings_apply_at_once_and_are_saved() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), |_| {});
    let settings_file = config.settings_file.clone();
    let core = build_core(config).await.unwrap();
    let mut settings = rd_store::load_settings(&settings_file).unwrap();
    settings.click_n_load = true;
    settings.max_parallel_downloads = 7;

    core.send(Command::SetSettings(Box::new(settings.clone())));

    wait_for(&core, "Click'n'Load server", |s| s.cnl_addr.is_some()).await;
    assert_eq!(rd_store::load_settings(&settings_file).unwrap(), settings);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn packages_with_the_same_name_stay_apart() {
    let files: Vec<Vec<u8>> = (0..4).map(|seed| data(1000, 20 + seed)).collect();
    let server = serve(&[
        ("/1.bin", &files[0]),
        ("/2.bin", &files[1]),
        ("/3.bin", &files[2]),
        ("/4.bin", &files[3]),
    ])
    .await;
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(setup(dir.path(), |_| {})).await.unwrap();

    add_and_start(&core, &[server.url("/1.bin"), server.url("/2.bin")], 2).await;
    wait_for(&core, "first package finished", |s| all_finished(s, 2)).await;
    add_and_start(&core, &[server.url("/3.bin"), server.url("/4.bin")], 4).await;
    let finished = wait_for(&core, "both finished", |s| all_finished(s, 4)).await;

    let names: Vec<&str> = finished.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["127.0.0.1", "127.0.0.1"]);
    assert_ne!(finished.packages[0].id, finished.packages[1].id);
    assert!(finished.packages.iter().all(|p| p.links.len() == 2));
    let folder = downloads(dir.path()).join("127.0.0.1");
    assert_eq!(names_in(&folder), ["1.bin", "2.bin", "3.bin", "4.bin"]);
    core.shutdown().await;

    let core = build_core(config(dir.path())).await.unwrap();
    assert_eq!(first_snapshot(&core).await.packages, finished.packages);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_picked_variant_renames_the_file_and_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let two_variants = extractor(r"^https://video\.example/", |url| {
        let mut item = stub_item(url.as_str(), "clip.mp4", "dummy");
        let mut audio = item.variants[0].clone();
        item.variants[0].container = "mp4".to_owned();
        audio.label = "audio m4a".to_owned();
        audio.container = "m4a".to_owned();
        audio.size = Some(7);
        audio.audio_only = true;
        item.variants.push(audio);
        Ok(Resolved::Items(vec![item]))
    });
    let plugins = || Plugins {
        extractors: vec![two_variants.clone()],
        downloaders: Vec::new(),
        post_processors: Vec::new(),
    };
    let core = build_core(with_plugins(dir.path(), plugins()))
        .await
        .unwrap();
    core.send(Command::AddText {
        text: "https://video.example/v".to_owned(),
        deep_analyse: false,
    });
    let checked = wait_for(&core, "checked link", |s| links(s).len() == 1).await;
    let id = links(&checked)[0].id;

    core.send(Command::SelectVariant { link: id, index: 5 });
    core.send(Command::SelectVariant { link: id, index: 1 });
    let picked = wait_for(&core, "picked variant", |s| links(s)[0].selected == 1).await;
    let audio = links(&picked)[0].clone();
    assert_eq!(audio.file_name, "clip.m4a");
    assert_eq!(audio.total, Some(7));
    core.shutdown().await;

    let core = build_core(with_plugins(dir.path(), plugins()))
        .await
        .unwrap();
    let reloaded = first_snapshot(&core).await;
    assert_eq!(links(&reloaded)[0], &audio);

    // In Downloads the choice is made: a pick is ignored.
    core.send(Command::StartPending {
        packages: vec![reloaded.packages[0].id],
        paused: true,
    });
    core.send(Command::SelectVariant { link: id, index: 0 });
    // Commands run in order: once the marker shows, the pick above was handled.
    core.send(Command::AddText {
        text: "https://video.example/marker".to_owned(),
        deep_analyse: false,
    });
    let later = wait_for(&core, "marker link", |s| links(s).len() == 2).await;
    let kept = links(&later).into_iter().find(|l| l.id == id).unwrap();
    assert_eq!(
        (kept.selected, kept.status.clone()),
        (1, LinkStatus::Paused)
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_moves_only_downloadable_links_and_leaves_failed_ones_on_add_links() {
    let file = data(1000, 30);
    let server = serve(&[("/a.bin", &file)]).await;
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(setup(dir.path(), |_| {})).await.unwrap();

    add_and_start(
        &core,
        &[server.url("/a.bin"), server.url("/missing.bin")],
        2,
    )
    .await;
    let split = wait_for(&core, "a finished", |s| {
        links(s).len() == 2 && link(s, "a.bin").status == LinkStatus::Finished
    })
    .await;

    let pages: Vec<(PackageList, Vec<&str>)> = split
        .packages
        .iter()
        .map(|p| {
            (
                p.list,
                p.links.iter().map(|l| l.file_name.as_str()).collect(),
            )
        })
        .collect();
    assert_eq!(
        pages,
        [
            (PackageList::Downloads, vec!["a.bin"]),
            (PackageList::AddLinks, vec!["missing.bin"]),
        ]
    );
    assert_eq!(split.packages[0].name, split.packages[1].name);
    core.shutdown().await;

    let core = build_core(config(dir.path())).await.unwrap();
    assert_eq!(first_snapshot(&core).await.packages, split.packages);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn package_name_and_folder_are_editable_but_stay_inside_the_download_folder() {
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![dummy_extractor()],
            ..Plugins::default()
        },
    ))
    .await
    .unwrap();
    let root = downloads(dir.path());
    core.send(Command::AddText {
        text: "https://dummy.example/1".to_owned(),
        deep_analyse: false,
    });
    let checked = wait_for(&core, "checked link", |s| links(s).len() == 1).await;
    let package = checked.packages[0].id;
    let shown = |s: &Snapshot| (s.packages[0].name.clone(), s.packages[0].folder.clone());

    core.send(Command::RenamePackage {
        package,
        name: "   ".to_owned(),
    });
    core.send(Command::RenamePackage {
        package,
        name: "Live: 2024".to_owned(),
    });
    core.send(Command::SetPackageFolder {
        package,
        folder: "Concerts/Live".to_owned(),
    });
    let edited = wait_for(&core, "edited package", |s| {
        s.packages[0].name != "dummy.example"
    })
    .await;
    assert_eq!(
        shown(&edited),
        ("Live_ 2024".to_owned(), root.join("Concerts/Live"))
    );

    for outside in ["../escape", "/tmp/elsewhere", "a/../../escape"] {
        core.send(Command::SetPackageFolder {
            package,
            folder: outside.to_owned(),
        });
    }
    // An absolute path inside the download folder is fine.
    core.send(Command::SetPackageFolder {
        package,
        folder: root.join("Music").to_string_lossy().into_owned(),
    });
    let inside = wait_for(&core, "folder inside", |s| {
        s.packages[0].folder != root.join("Concerts/Live")
    })
    .await;
    assert_eq!(inside.packages[0].folder, root.join("Music"));
    core.shutdown().await;

    let core = build_core(with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![dummy_extractor()],
            ..Plugins::default()
        },
    ))
    .await
    .unwrap();
    let reloaded = first_snapshot(&core).await;
    assert_eq!(
        shown(&reloaded),
        ("Live_ 2024".to_owned(), root.join("Music"))
    );

    // A blank folder makes it automatic again: one file goes into the download folder itself.
    core.send(Command::SetPackageFolder {
        package,
        folder: " ".to_owned(),
    });
    let automatic = wait_for(&core, "automatic folder", |s| s.packages[0].folder == root).await;
    assert_eq!(automatic.packages[0].name, "Live_ 2024");
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check_again_replaces_the_failed_entry_in_its_package() {
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let flaky = extractor(r"^https://flaky\.example/", move |url| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(ExtractError::Network("down".to_owned()));
        }
        Ok(Resolved::Items(vec![stub_item(
            url.as_str(),
            "f.txt",
            "dummy",
        )]))
    });
    let core = build_core(with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![flaky],
            ..Plugins::default()
        },
    ))
    .await
    .unwrap();
    core.send(Command::AddText {
        text: "https://flaky.example/f.txt".to_owned(),
        deep_analyse: false,
    });
    let failed = wait_for(&core, "failed check", |s| links(s).len() == 1).await;
    let (package, old) = (failed.packages[0].id, links(&failed)[0].id);
    assert!(!links(&failed)[0].startable);
    core.send(Command::RenamePackage {
        package,
        name: "Mine".to_owned(),
    });

    for _ in 0..2 {
        core.send(Command::Recheck {
            link: old,
            allow_local: false,
        });
    }

    let rechecked = wait_for(&core, "rechecked link", |s| {
        links(s).first().is_some_and(|l| l.startable)
    })
    .await;
    assert_eq!(rechecked.packages.len(), 1);
    assert_eq!(
        (
            rechecked.packages[0].id,
            rechecked.packages[0].name.as_str()
        ),
        (package, "Mine")
    );
    assert_eq!(links(&rechecked).len(), 1);
    assert_ne!(links(&rechecked)[0].id, old);
    // The second click (while checking or after the entry was replaced) checks nothing more.
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_chunk_count_applies_to_the_next_download_without_a_restart() {
    let file = data(3 * MIB, 9);
    let server = serve(&[("/big.bin", &file)]).await;
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), |settings| settings.chunks_per_download = 1);
    let settings_file = config.settings_file.clone();
    let core = build_core(config).await.unwrap();
    let mut settings = rd_store::load_settings(&settings_file).unwrap();
    settings.chunks_per_download = 4;

    core.send(Command::SetSettings(Box::new(settings)));
    wait_for(&core, "new settings", |s| {
        s.settings.chunks_per_download == 4
    })
    .await;
    add_and_start(&core, &[server.url("/big.bin")], 1).await;
    wait_for(&core, "finished download", |s| all_finished(s, 1)).await;

    // With one connection only `bytes=0-` is asked for; more connections ask for later ranges too.
    assert!(
        server.take_range_starts().iter().any(|&start| start > 0),
        "still one connection"
    );
    assert_eq!(
        std::fs::read(downloads(dir.path()).join("big.bin")).unwrap(),
        file
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plain_archive_passwords_move_to_the_password_store_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let passwords = Arc::new(rd_store::MemoryPasswords::default());
    let config = CoreConfig {
        passwords: passwords.clone(),
        ..setup(dir.path(), |_| {})
    };
    let mut text = std::fs::read_to_string(&config.settings_file).unwrap();
    text.push_str("archive_passwords = [\"one\", \"two\"]\n");
    std::fs::write(&config.settings_file, text).unwrap();
    let settings_file = config.settings_file.clone();

    let core = build_core(config).await.unwrap();

    assert_eq!(
        rd_store::PasswordStore::load(&*passwords).unwrap(),
        ["one", "two"]
    );
    let written = std::fs::read_to_string(&settings_file).unwrap();
    assert!(!written.contains("archive_passwords"), "{written}");
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn click_n_load_turned_off_frees_its_port() {
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(setup(dir.path(), |s| s.click_n_load = true))
        .await
        .unwrap();
    let on = wait_for(&core, "Click'n'Load server", |s| s.cnl_addr.is_some()).await;
    let addr = on.cnl_addr.unwrap();

    let mut settings = (*on.settings).clone();
    settings.click_n_load = false;
    core.send(Command::SetSettings(Box::new(settings)));

    wait_for(&core, "Click'n'Load off", |s| s.cnl_addr.is_none()).await;
    // The accept loop is aborted on its own task, so the port frees a moment later.
    wait_until("port free", || std::net::TcpListener::bind(addr).is_ok()).await;
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_download_running_across_a_settings_rebuild_finishes_intact() {
    let file = data(3 * MIB, 15);
    let server = serve(&[("/rebuild.bin", &file)]).await;
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(slow(dir.path(), |_| {})).await.unwrap();

    add_and_start(&core, &[server.url("/rebuild.bin")], 1).await;
    let running = wait_for(&core, "some bytes", |s| {
        links(s).first().is_some_and(|l| l.downloaded > 0)
    })
    .await;
    let mut settings = (*running.settings).clone();
    settings.chunks_per_download = 4;
    core.send(Command::SetSettings(Box::new(settings)));

    let done = wait_for(&core, "finished download", |s| all_finished(s, 1)).await;
    assert_eq!(done.settings.chunks_per_download, 4);
    assert_eq!(
        std::fs::read(downloads(dir.path()).join("rebuild.bin")).unwrap(),
        file
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unstarted_packages_follow_a_new_download_folder() {
    let dir = tempfile::tempdir().unwrap();
    let core = build_core(with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![dummy_extractor()],
            ..Plugins::default()
        },
    ))
    .await
    .unwrap();
    core.send(Command::AddText {
        text: "https://dummy.example/1".to_owned(),
        deep_analyse: false,
    });
    let checked = wait_for(&core, "checked link", |s| links(s).len() == 1).await;
    let moved = dir.path().join("elsewhere");

    let mut settings = (*checked.settings).clone();
    settings.download_folder = moved.clone();
    core.send(Command::SetSettings(Box::new(settings)));

    wait_for(&core, "package in the new folder", |s| {
        s.packages[0].folder.starts_with(&moved)
    })
    .await;
    core.shutdown().await;
}

#[tokio::test]
async fn a_blocked_local_link_found_on_a_page_resolves_after_allow_anyway() {
    let dir = tempfile::tempdir().unwrap();
    let page = extractor(r"^https://page\.example/", |_| {
        Ok(Resolved::Links(vec![
            Url::parse("http://127.0.0.1:9/f.txt").unwrap(),
        ]))
    });
    let local = extractor(r"^http://127\.0\.0\.1:9/", |url| {
        Ok(Resolved::Items(vec![stub_item(
            url.as_str(),
            "f.txt",
            "dummy",
        )]))
    });
    let core = build_core(with_plugins(
        dir.path(),
        Plugins {
            extractors: vec![page, local],
            ..Plugins::default()
        },
    ))
    .await
    .unwrap();
    core.send(Command::AddText {
        text: "https://page.example/".to_owned(),
        deep_analyse: false,
    });
    let found = wait_for(&core, "blocked link", |s| links(s).len() == 1).await;
    let blocked = links(&found)[0];
    assert_eq!(
        (blocked.url.as_str(), &blocked.status, blocked.startable),
        (
            "http://127.0.0.1:9/f.txt",
            &LinkStatus::Failed {
                reason: "blocked: local address".to_owned()
            },
            false
        )
    );

    core.send(Command::Recheck {
        link: blocked.id,
        allow_local: true,
    });

    let allowed = wait_for(&core, "allowed link", |s| {
        links(s).first().is_some_and(|l| l.startable)
    })
    .await;
    assert_eq!(links(&allowed)[0].status, LinkStatus::Online);
    assert_eq!(links(&allowed)[0].url.as_str(), "http://127.0.0.1:9/f.txt");
    core.shutdown().await;
}

fn stored_restrictions(dir: &Path) -> Vec<bool> {
    let stored = rd_store::Store::open(&config(dir).database)
        .unwrap()
        .load_packages()
        .unwrap();
    stored
        .iter()
        .flat_map(|package| &package.links)
        .map(|link| link.item.restricted)
        .collect()
}

#[tokio::test]
async fn a_found_link_stays_restricted_when_checked_again_until_allowed_anyway() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = || Plugins {
        extractors: vec![
            extractor(r"^https://page\.example/", |_| {
                Ok(Resolved::Links(vec![
                    Url::parse("https://cdn.example/f.txt").unwrap(),
                ]))
            }),
            extractor(r"^https://cdn\.example/", |url| {
                Ok(Resolved::Items(vec![stub_item(
                    url.as_str(),
                    "f.txt",
                    "dummy",
                )]))
            }),
        ],
        ..Plugins::default()
    };
    let core = build_core(with_plugins(dir.path(), plugins()))
        .await
        .unwrap();
    core.send(Command::AddText {
        text: "https://page.example/".to_owned(),
        deep_analyse: false,
    });
    let found = wait_for(&core, "found link", |s| links(s).len() == 1).await;
    let old = links(&found)[0].id;
    core.shutdown().await;
    assert_eq!(stored_restrictions(dir.path()), [true]);

    let checked_again = recheck_after_restart(dir.path(), plugins(), old, false).await;
    assert_eq!(stored_restrictions(dir.path()), [true]);

    recheck_after_restart(dir.path(), plugins(), checked_again, true).await;
    assert_eq!(stored_restrictions(dir.path()), [false]);
}

/// Starts the core on `dir`, rechecks `link` and stops it; returns the new link's id.
async fn recheck_after_restart(
    dir: &Path,
    plugins: Plugins,
    link: LinkId,
    allow_local: bool,
) -> LinkId {
    let core = build_core(with_plugins(dir, plugins)).await.unwrap();
    core.send(Command::Recheck { link, allow_local });
    let rechecked = wait_for(&core, "rechecked link", |s| {
        links(s).first().is_some_and(|l| l.id != link)
    })
    .await;
    core.shutdown().await;
    links(&rechecked)[0].id
}

/// Core with one "Pack" package of two files to download, run through `post_processor`.
async fn pack_core(
    dir: &Path,
    cleanup: FinishedCleanup,
    post_processor: Arc<dyn PostProcessor>,
) -> Core {
    let pack = extractor(r"^https://pack\.example/", |_| {
        let mut items = vec![
            stub_item("https://pack.example/a.txt", "a.txt", "dummy"),
            stub_item("https://pack.example/b.txt", "b.txt", "dummy"),
        ];
        for item in &mut items {
            item.package_hint = Some("Pack".to_owned());
        }
        Ok(Resolved::Items(items))
    });
    let config = CoreConfig {
        plugins: Plugins {
            extractors: vec![pack],
            downloaders: vec![downloader("dummy", Behaviour::Write)],
            post_processors: vec![post_processor],
        },
        ..setup(dir, |settings| settings.finished_cleanup = cleanup)
    };
    let core = build_core(config).await.unwrap();
    add_and_start(&core, &[Url::parse("https://pack.example/").unwrap()], 2).await;
    core
}

/// The snapshot once the package's post-processing ended; a clean-up after it happens in the
/// same step, so this snapshot already shows it.
async fn after_post_processing(core: &Core) -> Arc<Snapshot> {
    wait_for(core, "post-processed package", |s| {
        s.packages.is_empty() || s.packages.iter().all(|package| package.post_processed)
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_package_leaves_the_list_after_post_processing_but_keeps_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let recorder = Arc::new(Recorder::default());
    let mut core = pack_core(
        dir.path(),
        FinishedCleanup::WhenPackageFinished,
        recorder.clone(),
    )
    .await;
    let Event::PackageFinished(package) = next_event(&mut core).await else {
        panic!("the package did not finish");
    };
    wait_for(&core, "cleaned-up package", |s| s.packages.is_empty()).await;
    let folder = downloads(dir.path()).join("Pack");
    assert_eq!(
        recorder.runs(),
        [(package, vec![folder.join("a.txt"), folder.join("b.txt")])]
    );
    core.shutdown().await;

    let stored = stored_packages(dir.path());
    assert!(stored.is_empty(), "{stored:?}");
    assert_eq!(names_in(&folder), ["a.txt", "b.txt"]);
}

struct FailingExtraction;

#[async_trait]
impl PostProcessor for FailingExtraction {
    fn id(&self) -> &'static str {
        "failing"
    }

    async fn run(&self, finished: &Finished<'_>) -> Result<(), PostProcessError> {
        match finished {
            Finished::Package(_) => Err(PostProcessError::Failed("broken archive".to_owned())),
            _ => Ok(()),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_package_whose_post_processing_failed_stays_in_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let core = pack_core(
        dir.path(),
        FinishedCleanup::WhenPackageFinished,
        Arc::new(FailingExtraction),
    )
    .await;

    let done = after_post_processing(&core).await;
    assert_eq!(links(&done).len(), 2);
    core.shutdown().await;
    assert_eq!(stored_packages(dir.path()).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_keeps_a_post_processed_package() {
    let dir = tempfile::tempdir().unwrap();
    let core = pack_core(
        dir.path(),
        FinishedCleanup::Never,
        Arc::new(Recorder::default()),
    )
    .await;

    let done = after_post_processing(&core).await;
    assert_eq!(links(&done).len(), 2);
    core.shutdown().await;
}

fn stored_packages(dir: &Path) -> Vec<Package> {
    rd_store::Store::open(&config(dir).database)
        .unwrap()
        .load_packages()
        .unwrap()
}

fn stored_link(id: i64, file_name: &str, status: LinkStatus, final_path: Option<PathBuf>) -> Link {
    Link {
        id: LinkId(id),
        item: stub_item(
            &format!("https://files.example/{file_name}"),
            file_name,
            "dummy",
        ),
        status,
        part_path: None,
        final_path,
        state: None,
    }
}

/// A link whose check failed: nothing to download.
fn unchecked_link(id: i64) -> Link {
    let mut link = stored_link(
        id,
        "gone.txt",
        LinkStatus::Failed {
            reason: "offline".to_owned(),
        },
        None,
    );
    link.item.variants.clear();
    link
}

fn stored_package(id: i64, folder: &Path, links: Vec<Link>) -> Package {
    Package {
        id: PackageId(id),
        name: format!("p{id}"),
        folder: folder.to_path_buf(),
        list: PackageList::Downloads,
        subfolder: None,
        links,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn complete_packages_are_cleaned_up_at_start_before_the_first_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let config = setup(dir.path(), |settings| {
        settings.finished_cleanup = FinishedCleanup::AtStart;
    });
    let folder = downloads(dir.path());
    std::fs::create_dir_all(&folder).unwrap();
    let done = |name: &str| {
        let path = folder.join(name);
        std::fs::write(&path, b"hello").unwrap();
        Some(path)
    };
    let failed = LinkStatus::Failed {
        reason: "404".to_owned(),
    };
    let packages = [
        // Partly finished (one failed): the finished link stays with it.
        stored_package(
            1,
            &folder,
            vec![
                stored_link(10, "done.txt", LinkStatus::Finished, done("done.txt")),
                stored_link(11, "broken.txt", failed, None),
            ],
        ),
        stored_package(
            2,
            &folder,
            vec![stored_link(
                20,
                "alone.txt",
                LinkStatus::Finished,
                done("alone.txt"),
            )],
        ),
        // Complete, but a restart cut its post-processing off: it stays until that ran again.
        stored_package(
            3,
            &folder,
            vec![stored_link(
                30,
                "late.txt",
                LinkStatus::Finished,
                done("late.txt"),
            )],
        ),
        // Partly finished: the finished part stays for the extraction once the rest is done.
        stored_package(
            4,
            &folder,
            vec![
                stored_link(40, "part1.rar", LinkStatus::Finished, done("part1.rar")),
                stored_link(41, "part2.rar", LinkStatus::Paused, None),
            ],
        ),
        // Complete and post-processed, with a link that failed when checked: only that one stays.
        stored_package(
            5,
            &folder,
            vec![
                stored_link(50, "got.txt", LinkStatus::Finished, done("got.txt")),
                unchecked_link(51),
            ],
        ),
    ];
    let mut store = rd_store::Store::open(&config.database).unwrap();
    store.save_packages(&packages).unwrap();
    store.mark_post_processed(PackageId(2)).unwrap();
    store.mark_post_processed(PackageId(5)).unwrap();
    drop(store);

    let core = build_core(config).await.unwrap();
    let first = first_snapshot(&core).await;
    let left: Vec<(PackageId, LinkId)> = first
        .packages
        .iter()
        .flat_map(|package| package.links.iter().map(|link| (package.id, link.id)))
        .collect();
    assert_eq!(
        left,
        [
            (PackageId(1), LinkId(10)),
            (PackageId(1), LinkId(11)),
            (PackageId(3), LinkId(30)),
            (PackageId(4), LinkId(40)),
            (PackageId(4), LinkId(41)),
            (PackageId(5), LinkId(51)),
        ]
    );
    core.shutdown().await;

    let stored = stored_packages(dir.path());
    let stored_links: Vec<LinkId> = stored
        .iter()
        .flat_map(|package| package.links.iter().map(|link| link.id))
        .collect();
    assert_eq!(
        stored_links,
        [
            LinkId(10),
            LinkId(11),
            LinkId(30),
            LinkId(40),
            LinkId(41),
            LinkId(51)
        ]
    );
    assert_eq!(
        names_in(&folder),
        ["alone.txt", "done.txt", "got.txt", "late.txt", "part1.rar"]
    );
}
