// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too.
#![cfg(test)]
#![cfg(unix)]
//! Tool status and the daily yt-dlp release check, against a fake yt-dlp and a local release server.

use std::convert::Infallible;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::Response;
use hyper_util::rt::TokioIo;
use rd_app::core::{Command, Core, CoreConfig, Snapshot, ToolStatus, build_core};
use rd_core::{
    Link, LinkId, LinkStatus, MediaItem, Package, PackageId, PackageList, Settings, Transfer,
    Variant,
};
use rd_ytdlp::Releases;
use tokio::net::TcpListener;
use url::Url;

const HOUR: u64 = 60 * 60;

/// Answers every request with a "latest release" JSON and counts the requests.
async fn release_api(requests: Arc<AtomicUsize>) -> Releases {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let requests = Arc::clone(&requests);
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |_| {
                    requests.fetch_add(1, Ordering::SeqCst);
                    let body = Bytes::from_static(br#"{"tag_name":"2026.11.23"}"#);
                    async move { Ok::<_, Infallible>(Response::new(Full::new(body))) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Releases::new(
        base.join("latest").unwrap(),
        base.join("download/").unwrap(),
    )
}

/// A configured fake yt-dlp 2026.01.01 that logs its arguments, and the release check last run
/// `checked_ago` seconds ago.
async fn core_with(dir: &Path, checked_ago: u64, requests: &Arc<AtomicUsize>) -> Core {
    let ytdlp = dir.join("yt-dlp");
    std::fs::write(
        &ytdlp,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$(dirname \"$0\")/args\"\necho 2026.01.01\n",
    )
    .unwrap();
    std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = CoreConfig {
        cnl_port: 0,
        releases: release_api(Arc::clone(requests)).await,
        ..CoreConfig::in_dir(dir)
    };
    let settings = Settings {
        download_folder: dir.join("downloads"),
        click_n_load: false,
        ytdlp_path: Some(ytdlp),
        ytdlp_release_checked: Some(now() - checked_ago),
        ..Settings::default()
    };
    rd_store::save_settings(&config.settings_file, &settings).unwrap();
    build_core(config).await.unwrap()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

async fn tools_when(core: &Core, done: impl Fn(&ToolStatus) -> bool) -> ToolStatus {
    let mut snapshots = core.watch();
    let waited = tokio::time::timeout(
        Duration::from_secs(10),
        snapshots.wait_for(|snapshot: &Arc<Snapshot>| done(&snapshot.tools)),
    )
    .await;
    match waited {
        Ok(Ok(snapshot)) => snapshot.tools.clone(),
        _ => panic!("timed out: {:#?}", core.snapshot().tools),
    }
}

fn settings(dir: &Path) -> Settings {
    rd_store::load_settings(&dir.join("settings.toml")).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn release_check_within_24_hours_sends_no_request() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let core = core_with(dir.path(), 23 * HOUR, &requests).await;

    let tools = tools_when(&core, |tools| tools.ytdlp.is_some() && !tools.busy).await;

    assert_eq!(tools.ytdlp.as_deref(), Some("2026.01.01"));
    assert!(!tools.ytdlp_managed);
    assert_eq!(tools.ytdlp_update, None);
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn due_release_check_shows_the_update_and_remembers_the_time() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let started = now();
    let core = core_with(dir.path(), 25 * HOUR, &requests).await;

    let tools = tools_when(&core, |tools| tools.ytdlp_update.is_some()).await;

    assert_eq!(tools.ytdlp.as_deref(), Some("2026.01.01"));
    assert_eq!(tools.ytdlp_update.as_deref(), Some("2026.11.23"));
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    core.shutdown().await;
    assert!(settings(dir.path()).ytdlp_release_checked.unwrap() >= started);
    assert!(!dir.path().join("tools/yt-dlp").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_of_an_own_install_runs_its_self_update() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let core = core_with(dir.path(), HOUR, &requests).await;
    tools_when(&core, |tools| tools.ytdlp.is_some() && !tools.busy).await;

    core.send(Command::InstallYtDlp);
    let args = dir.path().join("args");
    let ran_update =
        || std::fs::read_to_string(&args).is_ok_and(|args| args.lines().any(|arg| arg == "-U"));
    let waited = tokio::time::timeout(Duration::from_secs(10), async {
        while !ran_update() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;

    assert!(waited.is_ok(), "yt-dlp -U never ran");
    assert_eq!(tools_when(&core, |tools| !tools.busy).await.error, None);
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert!(!dir.path().join("tools/yt-dlp").exists());
    core.shutdown().await;
}

/// Serves the same small HTML page without links on every path.
async fn html_page() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/watch", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(|_| async {
                    let body = Full::new(Bytes::from_static(b"<html><body>video</body></html>"));
                    let response = Response::builder()
                        .header("content-type", "text/html")
                        .body(body)
                        .unwrap();
                    Ok::<_, Infallible>(response)
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    url
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_added_while_yt_dlp_is_looked_up_is_resolved_by_it() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rd-ytdlp/tests/fixtures/video.json"
    );
    std::fs::copy(fixture, dir.path().join("video.json")).unwrap();
    let ytdlp = dir.path().join("yt-dlp");
    // A slow `--version`, so the link arrives before the lookup is done.
    std::fs::write(
        &ytdlp,
        "#!/bin/sh\ncase \" $* \" in *\" --version \"*) sleep 1; echo 2026.01.01; exit 0;; esac\n\
         cat \"$(dirname \"$0\")/video.json\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();
    let nowhere = Url::parse("http://127.0.0.1:9/").unwrap();
    let config = CoreConfig {
        cnl_port: 0,
        releases: Releases::new(nowhere.clone(), nowhere),
        ..CoreConfig::in_dir(dir.path())
    };
    let settings = Settings {
        download_folder: dir.path().join("downloads"),
        click_n_load: false,
        ytdlp_path: Some(ytdlp),
        ytdlp_release_checked: Some(now()),
        ..Settings::default()
    };
    rd_store::save_settings(&config.settings_file, &settings).unwrap();
    let core = build_core(config).await.unwrap();

    core.send(Command::AddText {
        text: html_page().await.to_string(),
        deep_analyse: false,
    });

    let mut snapshots = core.watch();
    let added = tokio::time::timeout(
        Duration::from_secs(10),
        snapshots.wait_for(|snapshot: &Arc<Snapshot>| {
            snapshot
                .packages
                .iter()
                .any(|package| !package.links.is_empty())
        }),
    )
    .await;
    assert!(added.is_ok(), "link never added: {:#?}", core.snapshot());
    let snapshot = core.snapshot();
    let link = &snapshot.packages[0].links[0];
    assert_eq!(link.title, "Me at the zoo");
    assert_eq!(link.status, LinkStatus::Online);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_queued_yt_dlp_download_resumes_with_yt_dlp_after_the_hold() {
    let dir = tempfile::tempdir().unwrap();
    let ytdlp = dir.path().join("yt-dlp");
    // A slow `--version`; a download writes `media.mp4` where `-o` points and prints its path.
    std::fs::write(
        &ytdlp,
        "#!/bin/sh\ncase \" $* \" in *\" --version \"*) sleep 1; echo 2026.01.01; exit 0;; esac\n\
         while [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=\"$2\"; shift; done\n\
         file=\"${out%.*}.mp4\"; echo video > \"$file\"; echo \"rdpath $file\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();
    let nowhere = Url::parse("http://127.0.0.1:9/").unwrap();
    let config = CoreConfig {
        cnl_port: 0,
        releases: Releases::new(nowhere.clone(), nowhere),
        ..CoreConfig::in_dir(dir.path())
    };
    let downloads = dir.path().join("downloads");
    let settings = Settings {
        download_folder: downloads.clone(),
        click_n_load: false,
        ytdlp_path: Some(ytdlp),
        ytdlp_release_checked: Some(now()),
        ..Settings::default()
    };
    rd_store::save_settings(&config.settings_file, &settings).unwrap();
    let url = Url::parse("https://video.example/watch").unwrap();
    let link = Link {
        id: LinkId(2),
        item: MediaItem {
            source_url: url.clone(),
            title: "clip".to_owned(),
            file_name: "clip.mp4".to_owned(),
            size: None,
            variants: vec![Variant {
                label: "best".to_owned(),
                transfer: Transfer::YtDlp {
                    url,
                    format: "best".to_owned(),
                    account: None,
                },
                height: None,
                bitrate: None,
                codecs: None,
                container: "mp4".to_owned(),
                size: None,
                audio_only: false,
            }],
            selected: 0,
            package_hint: None,
            headers: Vec::new(),
            restricted: false,
        },
        status: LinkStatus::Queued,
        part_path: None,
        final_path: None,
        state: None,
    };
    let package = Package {
        id: PackageId(1),
        name: "clip".to_owned(),
        folder: downloads.clone(),
        list: PackageList::Downloads,
        subfolder: None,
        links: vec![link],
    };
    rd_store::Store::open(&config.database)
        .unwrap()
        .save_packages(&[package])
        .unwrap();
    let core = build_core(config).await.unwrap();

    let mut snapshots = core.watch();
    let finished = tokio::time::timeout(
        Duration::from_secs(10),
        snapshots.wait_for(|snapshot: &Arc<Snapshot>| {
            snapshot
                .packages
                .iter()
                .flat_map(|package| &package.links)
                .any(|link| link.status != LinkStatus::Queued && link.status != LinkStatus::Running)
        }),
    )
    .await;
    assert!(finished.is_ok(), "never ended: {:#?}", core.snapshot());
    let snapshot = core.snapshot();
    assert_eq!(snapshot.packages[0].links[0].status, LinkStatus::Finished);
    assert_eq!(
        std::fs::read(downloads.join("clip.mp4")).unwrap(),
        b"video\n"
    );
    core.shutdown().await;
}
