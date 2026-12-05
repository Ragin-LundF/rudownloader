// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use rd_core::plugin::{
    ContainerImporter, DownloadCtx, DownloadError, DownloadOutcome, Downloader, DownloaderRegistry,
    ExtractError, Extractor, ExtractorRegistry, Finished, ImportError, ImporterRegistry,
    PostProcessError, PostProcessor, PostProcessorChain, ResolveCtx,
};
use rd_core::{
    DownloadState, Package, PackageId, PackageList, Resolved, SegmentBitmap, SegmentState, Transfer,
};
use url::Url;

struct DummyExtractor {
    id: &'static str,
    patterns: Vec<&'static str>,
    priority: i32,
}

#[async_trait]
impl Extractor for DummyExtractor {
    fn id(&self) -> &'static str {
        self.id
    }

    fn patterns(&self) -> &[&'static str] {
        &self.patterns
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    async fn resolve(&self, _url: &Url, _ctx: &ResolveCtx) -> Result<Resolved, ExtractError> {
        Err(ExtractError::Unsupported)
    }
}

/// Pending on the first poll, ready on the second: stands in for waiting on the network.
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: std::pin::Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        Poll::Pending
    }
}

/// Marks one segment done after "flushing" it, then waits for the next one.
struct DummyDownloader;

#[async_trait]
impl Downloader for DummyDownloader {
    fn protocol(&self) -> &'static str {
        "http"
    }

    async fn download(
        &self,
        _transfer: &Transfer,
        ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError> {
        let mut done = SegmentBitmap::new(2);
        done.set(0);
        *ctx.state.lock().unwrap() = Some(DownloadState::Segments(SegmentState { done }));
        YieldOnce(false).await;
        Ok(DownloadOutcome::Completed {
            path: ctx.part_path.with_extension(""),
        })
    }
}

fn extractor(id: &'static str, patterns: Vec<&'static str>, priority: i32) -> Arc<dyn Extractor> {
    Arc::new(DummyExtractor {
        id,
        patterns,
        priority,
    })
}

fn ids(found: &[Arc<dyn Extractor>]) -> Vec<&'static str> {
    found.iter().map(|extractor| extractor.id()).collect()
}

#[test]
fn extractor_registry_returns_matching_extractors_by_priority() {
    let registry = ExtractorRegistry::new(vec![
        extractor("generic", vec![r"^https?://"], -10),
        extractor(
            "site",
            vec![r"^https://site\.example/video/", r"^https://site\.example/"],
            10,
        ),
    ])
    .unwrap();

    let video = Url::parse("https://site.example/video/1").unwrap();
    let other = Url::parse("https://other.example/file.zip").unwrap();

    assert_eq!(ids(&registry.matching(&video)), ["site", "generic"]);
    assert_eq!(ids(&registry.matching(&other)), ["generic"]);
}

#[test]
fn extractor_registry_rejects_invalid_pattern() {
    assert!(ExtractorRegistry::new(vec![extractor("broken", vec!["("], 0)]).is_err());
}

#[test]
fn downloader_registry_finds_by_protocol_key_and_reports_unknown_as_unsupported() {
    let mut registry = DownloaderRegistry::default();
    registry.register(Arc::new(DummyDownloader));
    let transfer = Transfer::Http {
        url: Url::parse("https://files.example/a.bin").unwrap(),
    };

    let found = registry.get(transfer.protocol()).unwrap();
    assert_eq!(found.protocol(), "http");

    let unknown = registry.get("torrent").err().unwrap();
    assert!(matches!(unknown, DownloadError::Unsupported(key) if key == "torrent"));
}

#[test]
fn guarded_lookup_uses_only_guarded_downloaders_and_refuses_the_rest() {
    let (normal, guarded): (Arc<dyn Downloader>, Arc<dyn Downloader>) =
        (Arc::new(DummyDownloader), Arc::new(DummyDownloader));
    let mut registry = DownloaderRegistry::default();
    registry.register(Arc::clone(&normal));

    assert!(matches!(
        registry.get_guarded("http").err(),
        Some(DownloadError::LocalAddress)
    ));

    registry.register_guarded(Arc::clone(&guarded));

    assert!(Arc::ptr_eq(
        &registry.get_guarded("http").unwrap(),
        &guarded
    ));
    assert!(Arc::ptr_eq(&registry.get("http").unwrap(), &normal));
}

#[test]
fn engine_reads_the_state_while_the_download_runs() {
    let state = Arc::new(Mutex::new(None));
    let ctx = DownloadCtx {
        headers: Vec::new(),
        part_path: PathBuf::from("/downloads/a.part"),
        state: Arc::clone(&state),
        downloaded: Arc::new(AtomicU64::new(0)),
        expected_size: None,
    };
    let transfer = Transfer::Http {
        url: Url::parse("https://files.example/a.bin").unwrap(),
    };
    let downloader = DummyDownloader;
    let mut download = pin!(downloader.download(&transfer, &ctx));
    let mut cx = Context::from_waker(Waker::noop());

    assert!(download.as_mut().poll(&mut cx).is_pending());
    let Some(DownloadState::Segments(snapshot)) = state.lock().unwrap().clone() else {
        panic!("no state while running");
    };
    assert!(snapshot.done.is_set(0) && !snapshot.done.is_set(1));
    assert!(matches!(
        download.poll(&mut cx),
        Poll::Ready(Ok(DownloadOutcome::Completed { .. }))
    ));
}

struct TextImporter;

#[async_trait]
impl ContainerImporter for TextImporter {
    fn id(&self) -> &'static str {
        "text"
    }

    fn accepts(&self, file_name: &str) -> bool {
        file_name.ends_with(".txt")
    }

    async fn import(&self, _data: &[u8]) -> Result<Vec<Url>, ImportError> {
        Ok(Vec::new())
    }
}

#[test]
fn importer_registry_finds_importer_by_file_name() {
    let mut registry = ImporterRegistry::default();
    registry.register(Arc::new(TextImporter));

    assert_eq!(registry.find("links.txt").map(|i| i.id()), Some("text"));
    assert!(registry.find("links.dlc").is_none());
}

struct RecordingStep {
    id: &'static str,
    fails: bool,
    log: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait]
impl PostProcessor for RecordingStep {
    fn id(&self) -> &'static str {
        self.id
    }

    async fn run(&self, _finished: &Finished<'_>) -> Result<(), PostProcessError> {
        self.log.lock().unwrap().push(self.id);
        if self.fails {
            return Err(PostProcessError::Failed(self.id.to_owned()));
        }
        Ok(())
    }
}

/// The dummy futures never wait, so one poll finishes them.
fn run_ready<F: Future>(future: F) -> F::Output {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("future was not ready"),
    }
}

#[test]
fn post_processor_chain_runs_in_order_and_stops_at_first_failure() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut chain = PostProcessorChain::default();
    for (id, fails) in [("remux", false), ("extract", true), ("never", false)] {
        chain.push(Arc::new(RecordingStep {
            id,
            fails,
            log: Arc::clone(&log),
        }));
    }
    let package = Package {
        id: PackageId(1),
        name: "p".to_owned(),
        folder: PathBuf::from("/tmp/p"),
        list: PackageList::Downloads,
        subfolder: None,
        links: Vec::new(),
    };

    let result = run_ready(chain.run(&Finished::Package(&package)));

    assert!(matches!(result, Err(PostProcessError::Failed(id)) if id == "extract"));
    assert_eq!(*log.lock().unwrap(), ["remux", "extract"]);
}
