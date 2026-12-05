#![cfg(test)]
#![cfg(target_os = "macos")]
//! Managed install against a local release server; no real network.

use std::collections::HashMap;
use std::convert::Infallible;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rd_ytdlp::{InstallError, Releases};
use tokio::net::TcpListener;
use url::Url;

const TAG: &str = "2026.11.23";
const BINARY: &[u8] = b"#!/bin/sh\necho 2026.11.23\n";
/// SHA-256 of [`BINARY`] (`shasum -a 256`).
const BINARY_SHA: &str = "7b0cf401f801781c2dd0e58a87d91eb0db9b928108af54f12fa46f400206edb7";
/// A served body starting with this answers `302 Found` to the URL after it.
const REDIRECT: &[u8] = b"REDIRECT ";

/// Serves fixed bodies by path, like GitHub's API and release downloads.
async fn serve(files: Vec<(String, Vec<u8>)>) -> Releases {
    let files: Arc<HashMap<String, Bytes>> = Arc::new(
        files
            .into_iter()
            .map(|(path, body)| (path, Bytes::from(body)))
            .collect(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let files = Arc::clone(&files);
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let response = match files.get(request.uri().path()) {
                        Some(body) if body.starts_with(REDIRECT) => Response::builder()
                            .status(StatusCode::FOUND)
                            .header("location", &body[REDIRECT.len()..])
                            .body(Full::default())
                            .unwrap(),
                        Some(body) => Response::new(Full::new(body.clone())),
                        None => Response::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(Full::default())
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
    Releases::new(
        base.join("latest").unwrap(),
        base.join("download/").unwrap(),
    )
}

async fn release(sums: &str) -> Releases {
    serve(vec![
        (
            "/latest".to_owned(),
            format!(r#"{{"tag_name":"{TAG}","name":"yt-dlp {TAG}"}}"#).into_bytes(),
        ),
        (
            format!("/download/{TAG}/SHA2-256SUMS"),
            sums.as_bytes().to_vec(),
        ),
        (format!("/download/{TAG}/yt-dlp_macos"), BINARY.to_vec()),
    ])
    .await
}

fn sums_with(hash: &str) -> String {
    format!("{}  yt-dlp\n{hash}  yt-dlp_macos\n", "1".repeat(64))
}

fn leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[tokio::test]
async fn latest_tag_comes_from_the_release_api() {
    let releases = release("").await;

    assert_eq!(releases.latest_tag().await.unwrap(), TAG);
}

#[tokio::test]
async fn verified_binary_is_installed_executable() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("tools/yt-dlp");
    let releases = release(&sums_with(BINARY_SHA)).await;

    releases.install(TAG, &target).await.unwrap();

    assert_eq!(std::fs::read(&target).unwrap(), BINARY);
    let mode = std::fs::metadata(&target).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    assert_eq!(leftovers(&dir.path().join("tools")), ["yt-dlp"]);
    let version = std::process::Command::new(&target).output().unwrap();
    assert_eq!(version.stdout, b"2026.11.23\n");
}

#[tokio::test]
async fn checksum_mismatch_keeps_the_old_binary() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("yt-dlp");
    std::fs::write(&target, "old").unwrap();
    let releases = release(&sums_with(&"0".repeat(64))).await;

    let result = releases.install(TAG, &target).await;

    assert!(
        matches!(result, Err(InstallError::ChecksumMismatch { ref actual, .. }) if actual == BINARY_SHA),
        "{result:?}"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
    assert_eq!(leftovers(dir.path()), ["yt-dlp"]);
}

#[tokio::test]
async fn binary_missing_from_the_sums_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("yt-dlp");
    let releases = release(&format!("{BINARY_SHA}  yt-dlp_macos.zip\n")).await;

    let result = releases.install(TAG, &target).await;

    assert!(
        matches!(result, Err(InstallError::MissingChecksum(_))),
        "{result:?}"
    );
    assert!(leftovers(dir.path()).is_empty());
}

#[tokio::test]
async fn missing_release_file_fails() {
    let dir = tempfile::tempdir().unwrap();
    let releases = release(&sums_with(BINARY_SHA)).await;

    let result = releases
        .install("2026.1.1", &dir.path().join("yt-dlp"))
        .await;

    assert!(
        matches!(result, Err(InstallError::Network(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn too_large_sums_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let releases = release(&"x".repeat(1024 * 1024 + 1)).await;

    let result = releases.install(TAG, &dir.path().join("yt-dlp")).await;

    assert!(
        matches!(result, Err(InstallError::TooLarge { ref file, .. }) if file == "SHA2-256SUMS"),
        "{result:?}"
    );
    assert!(leftovers(dir.path()).is_empty());
}

#[tokio::test]
async fn redirect_to_plain_http_is_refused() {
    let releases = serve(vec![(
        "/latest".to_owned(),
        [REDIRECT, b"http://example.invalid/latest"].concat(),
    )])
    .await;

    let result = releases.latest_tag().await;

    assert!(
        matches!(result, Err(InstallError::Network(ref error)) if error.is_redirect()),
        "{result:?}"
    );
}

#[tokio::test]
async fn stale_temp_file_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("yt-dlp");
    std::fs::write(dir.path().join("yt-dlp.download"), "stale leftover").unwrap();
    let releases = release(&sums_with(BINARY_SHA)).await;

    releases.install(TAG, &target).await.unwrap();

    assert_eq!(std::fs::read(&target).unwrap(), BINARY);
    assert_eq!(leftovers(dir.path()), ["yt-dlp"]);
}
