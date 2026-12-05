// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use async_trait::async_trait;
use rd_core::plugin::{
    DownloadCtx, DownloadError, DownloadOutcome, Downloader, DownloaderRegistry,
};
use rd_core::{LinkId, Transfer};
use rd_engine::{DownloadStatus, Limits, QueuedDownload, Scheduler, SchedulerEvent};
use tokio::runtime::Handle;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::{Semaphore, oneshot};
use url::Url;

/// "http" downloader that runs until the test releases one permit per download, and records how
/// many downloads ran at once, in total and per host.
struct Gate {
    counts: Mutex<Counts>,
    release: Semaphore,
}

#[derive(Default)]
struct Counts {
    total: usize,
    per_host: HashMap<String, usize>,
    max_total: usize,
    max_per_host: usize,
}

/// Counts a download as running until dropped, also when a pause aborts it.
struct Running<'a> {
    gate: &'a Gate,
    host: String,
}

impl<'a> Running<'a> {
    fn new(gate: &'a Gate, host: String) -> Self {
        let mut counts = gate.counts.lock().unwrap();
        counts.total += 1;
        let on_host = counts.per_host.entry(host.clone()).or_default();
        *on_host += 1;
        let on_host = *on_host;
        counts.max_total = counts.max_total.max(counts.total);
        counts.max_per_host = counts.max_per_host.max(on_host);
        Self { gate, host }
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut counts = self.gate.counts.lock().unwrap();
        counts.total -= 1;
        *counts.per_host.get_mut(&self.host).unwrap() -= 1;
    }
}

#[async_trait]
impl Downloader for Gate {
    fn protocol(&self) -> &'static str {
        "http"
    }

    async fn download(
        &self,
        transfer: &Transfer,
        _ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError> {
        let Transfer::Http { url } = transfer else {
            unreachable!()
        };
        let _running = Running::new(self, url.host_str().unwrap().to_owned());
        self.release.acquire().await.unwrap().forget();
        Ok(DownloadOutcome::Completed {
            path: PathBuf::from(url.path()),
        })
    }
}

fn scheduler(
    max_parallel: usize,
    max_per_host: usize,
) -> (Scheduler, UnboundedReceiver<SchedulerEvent>, Arc<Gate>) {
    let gate = Arc::new(Gate {
        counts: Mutex::default(),
        release: Semaphore::new(0),
    });
    let mut registry = DownloaderRegistry::default();
    registry.register(Arc::clone(&gate) as Arc<dyn Downloader>);
    let limits = Limits {
        max_parallel,
        max_per_host,
    };
    let (scheduler, events) = Scheduler::new(registry, limits, Handle::current());
    (scheduler, events, gate)
}

fn download(id: i64, host: &str) -> QueuedDownload {
    let url = Url::parse(&format!("http://{host}/{id}")).unwrap();
    download_of(id, host, Transfer::Http { url })
}

fn download_of(id: i64, host: &str, transfer: Transfer) -> QueuedDownload {
    QueuedDownload {
        id: LinkId(id),
        host: host.to_owned(),
        transfer,
        ctx: DownloadCtx {
            headers: Vec::new(),
            part_path: PathBuf::from("unused.part"),
            state: Arc::new(Mutex::new(None)),
            downloaded: Arc::new(AtomicU64::new(0)),
            expected_size: None,
        },
        restricted: false,
    }
}

/// Skips events until one for `id` matches and returns it, failing the test after 5 s.
async fn wait_for(
    events: &mut UnboundedReceiver<SchedulerEvent>,
    id: i64,
    matches: fn(&DownloadStatus) -> bool,
) -> DownloadStatus {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.id == LinkId(id) && matches(&event.status) {
                return event.status;
            }
        }
    })
    .await
    .expect("event not seen")
}

fn running(status: &DownloadStatus) -> bool {
    matches!(status, DownloadStatus::Running)
}

fn completed(status: &DownloadStatus) -> bool {
    matches!(status, DownloadStatus::Completed(_))
}

/// Lets the started downloads reach the gate.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn global_and_per_host_limits_are_never_exceeded() {
    let (scheduler, mut events, gate) = scheduler(3, 2);
    let hosts = ["a", "a", "a", "a", "b", "b", "b", "c", "c", "c"];
    for (id, host) in hosts.iter().enumerate() {
        scheduler.add(download(id as i64, host));
    }

    // First wave: 0 and 1 on host a, 4 on host b.
    tokio::time::timeout(Duration::from_secs(5), async {
        while gate.counts.lock().unwrap().total < 3 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("first wave not at the gate");

    gate.release.add_permits(hosts.len());
    let mut done = 0;
    while done < hosts.len() {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap();
        if completed(&event.status) {
            done += 1;
        }
    }

    let counts = gate.counts.lock().unwrap();
    assert_eq!(counts.max_total, 3);
    assert_eq!(counts.max_per_host, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn force_start_ignores_the_limits() {
    let (scheduler, mut events, gate) = scheduler(1, 1);
    scheduler.add(download(1, "a"));
    scheduler.add(download(2, "a"));
    wait_for(&mut events, 1, running).await;

    scheduler.force_start(LinkId(2));
    wait_for(&mut events, 2, running).await;
    settle().await;

    assert_eq!(gate.counts.lock().unwrap().total, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn paused_item_frees_its_slot_and_resumes_after_start() {
    let (scheduler, mut events, gate) = scheduler(1, 1);
    scheduler.add(download(1, "a"));
    scheduler.add(download(2, "a"));
    wait_for(&mut events, 1, running).await;

    scheduler.pause(LinkId(1));
    wait_for(&mut events, 2, running).await;
    settle().await;
    assert_eq!(
        gate.counts.lock().unwrap().total,
        1,
        "paused download aborted"
    );

    scheduler.start(LinkId(1));
    gate.release.add_permits(1);
    wait_for(&mut events, 2, completed).await;
    wait_for(&mut events, 1, running).await;
    gate.release.add_permits(1);
    wait_for(&mut events, 1, completed).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_protocol_fails_the_item_without_taking_a_slot() {
    let (scheduler, mut events, _gate) = scheduler(1, 1);
    let hls = Transfer::Hls {
        master_or_media: Url::parse("http://a/master.m3u8").unwrap(),
        variant_id: "720p".to_owned(),
    };
    scheduler.add(download_of(1, "a", hls));
    scheduler.add(download(2, "a"));

    wait_for(&mut events, 1, |status| {
        matches!(status, DownloadStatus::Failed(error) if matches!(**error, DownloadError::Unsupported(_)))
    })
    .await;
    wait_for(&mut events, 2, running).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn set_limits_starts_more_items() {
    let (scheduler, mut events, _gate) = scheduler(1, 1);
    scheduler.add(download(1, "a"));
    scheduler.add(download(2, "a"));
    wait_for(&mut events, 1, running).await;

    scheduler.set_limits(Limits {
        max_parallel: 2,
        max_per_host: 2,
    });

    wait_for(&mut events, 2, running).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopped_item_is_removed_and_frees_its_slot() {
    let (scheduler, mut events, _gate) = scheduler(1, 1);
    scheduler.add(download(1, "a"));
    scheduler.add(download(2, "a"));
    wait_for(&mut events, 1, running).await;

    scheduler.stop(LinkId(1));

    wait_for(&mut events, 1, |status| {
        matches!(status, DownloadStatus::Removed)
    })
    .await;
    wait_for(&mut events, 2, running).await;
}

/// One planned call of [`Scripted`].
enum Step {
    Fail,
    Panic,
    Skip,
    Done(&'static str),
    /// Blocks its worker thread, so an abort can't stop it, until released; then completes.
    Hold {
        entered: oneshot::Sender<()>,
        release: mpsc::Receiver<()>,
        path: &'static str,
    },
}

/// "http" downloader that plays the next planned step of the download's id on each call.
#[derive(Default)]
struct Scripted {
    steps: Mutex<HashMap<String, VecDeque<Step>>>,
}

impl Scripted {
    fn plan(&self, id: i64, step: Step) {
        let mut steps = self.steps.lock().unwrap();
        steps.entry(format!("/{id}")).or_default().push_back(step);
    }

    /// Plans a held call; returns the receiver for "entered" and the sender that releases it.
    fn plan_hold(&self, id: i64, path: &'static str) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (entered, entered_rx) = oneshot::channel();
        let (release_tx, release) = mpsc::channel();
        self.plan(
            id,
            Step::Hold {
                entered,
                release,
                path,
            },
        );
        (entered_rx, release_tx)
    }
}

#[async_trait]
impl Downloader for Scripted {
    fn protocol(&self) -> &'static str {
        "http"
    }

    async fn download(
        &self,
        transfer: &Transfer,
        _ctx: &DownloadCtx,
    ) -> Result<DownloadOutcome, DownloadError> {
        let Transfer::Http { url } = transfer else {
            unreachable!()
        };
        let step = {
            let mut steps = self.steps.lock().unwrap();
            steps.get_mut(url.path()).unwrap().pop_front().unwrap()
        };
        match step {
            Step::Fail => Err(DownloadError::Network("refused".to_owned())),
            Step::Panic => panic!("downloader bug"),
            Step::Skip => Ok(DownloadOutcome::Skipped {
                path: PathBuf::from("existing"),
            }),
            Step::Done(path) => Ok(DownloadOutcome::Completed {
                path: PathBuf::from(path),
            }),
            Step::Hold {
                entered,
                release,
                path,
            } => {
                entered.send(()).unwrap();
                release.recv().unwrap();
                Ok(DownloadOutcome::Completed {
                    path: PathBuf::from(path),
                })
            }
        }
    }
}

fn scripted(max_parallel: usize) -> (Scheduler, UnboundedReceiver<SchedulerEvent>, Arc<Scripted>) {
    let script = Arc::new(Scripted::default());
    let mut registry = DownloaderRegistry::default();
    registry.register(Arc::clone(&script) as Arc<dyn Downloader>);
    let limits = Limits {
        max_parallel,
        max_per_host: max_parallel,
    };
    let (scheduler, events) = Scheduler::new(registry, limits, Handle::current());
    (scheduler, events, script)
}

fn completed_at(status: &DownloadStatus) -> PathBuf {
    match status {
        DownloadStatus::Completed(DownloadOutcome::Completed { path }) => path.clone(),
        other => panic!("not completed: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_item_frees_its_slot_and_retries_after_start() {
    let (scheduler, mut events, script) = scripted(1);
    script.plan(1, Step::Fail);
    script.plan(1, Step::Done("retried"));
    script.plan(2, Step::Done("second"));
    scheduler.add(download(1, "a"));
    scheduler.add(download(2, "a"));

    wait_for(&mut events, 1, |status| {
        matches!(status, DownloadStatus::Failed(error) if matches!(**error, DownloadError::Network(_)))
    })
    .await;
    wait_for(&mut events, 2, completed).await;

    scheduler.start(LinkId(1));
    let status = wait_for(&mut events, 1, completed).await;
    assert_eq!(completed_at(&status), PathBuf::from("retried"));
}

#[tokio::test(flavor = "multi_thread")]
async fn panicking_downloader_fails_the_item_and_frees_its_slot() {
    let (scheduler, mut events, script) = scripted(1);
    script.plan(1, Step::Panic);
    script.plan(2, Step::Done("second"));
    scheduler.add(download(1, "a"));
    scheduler.add(download(2, "a"));

    wait_for(&mut events, 1, |status| {
        matches!(status, DownloadStatus::Failed(error) if matches!(**error, DownloadError::Panicked))
    })
    .await;
    wait_for(&mut events, 2, completed).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restricted_items_run_on_the_guarded_downloader() {
    let (open, guarded) = (Arc::new(Scripted::default()), Arc::new(Scripted::default()));
    open.plan(1, Step::Done("open"));
    guarded.plan(2, Step::Done("guarded"));
    let mut registry = DownloaderRegistry::default();
    registry.register(Arc::clone(&open) as Arc<dyn Downloader>);
    registry.register_guarded(Arc::clone(&guarded) as Arc<dyn Downloader>);
    // One at a time, so item 1's events come before item 2's.
    let limits = Limits {
        max_parallel: 1,
        max_per_host: 1,
    };
    let (scheduler, mut events) = Scheduler::new(registry, limits, Handle::current());

    scheduler.add(download(1, "a"));
    scheduler.add(QueuedDownload {
        restricted: true,
        ..download(2, "a")
    });

    let first = wait_for(&mut events, 1, completed).await;
    let second = wait_for(&mut events, 2, completed).await;
    assert_eq!(completed_at(&first), PathBuf::from("open"));
    assert_eq!(completed_at(&second), PathBuf::from("guarded"));
}

#[tokio::test(flavor = "multi_thread")]
async fn skipped_outcome_completes_the_item() {
    let (scheduler, mut events, script) = scripted(1);
    script.plan(1, Step::Skip);
    scheduler.add(download(1, "a"));

    let status = wait_for(&mut events, 1, completed).await;
    assert!(matches!(
        status,
        DownloadStatus::Completed(DownloadOutcome::Skipped { .. })
    ));
}

// Two held calls block two workers; the watcher tasks need more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_of_a_run_paused_and_started_again_is_ignored() {
    let (scheduler, mut events, script) = scripted(1);
    let (first_entered, release_first) = script.plan_hold(1, "stale");
    let (second_entered, release_second) = script.plan_hold(1, "fresh");
    scheduler.add(download(1, "a"));
    first_entered.await.unwrap();

    scheduler.pause(LinkId(1));
    scheduler.start(LinkId(1));
    second_entered.await.unwrap();
    release_first.send(()).unwrap();
    settle().await;
    release_second.send(()).unwrap();

    let status = wait_for(&mut events, 1, completed).await;
    assert_eq!(completed_at(&status), PathBuf::from("fresh"));
}

// Two held calls block two workers; the watcher tasks need more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_result_does_not_complete_an_item_added_again() {
    let (scheduler, mut events, script) = scripted(1);
    let (first_entered, release_first) = script.plan_hold(1, "stale");
    let (second_entered, release_second) = script.plan_hold(2, "second");
    script.plan(1, Step::Done("fresh"));
    scheduler.add(download(1, "a"));
    first_entered.await.unwrap();

    scheduler.stop(LinkId(1));
    scheduler.add(download(2, "a"));
    second_entered.await.unwrap();
    // Queued behind 2, never launched.
    scheduler.add(download(1, "a"));
    release_first.send(()).unwrap();
    settle().await;
    release_second.send(()).unwrap();

    let status = wait_for(&mut events, 1, completed).await;
    assert_eq!(completed_at(&status), PathBuf::from("fresh"));
}
