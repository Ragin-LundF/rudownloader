// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too (not only #[test] fns).
#![cfg(test)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use rd_core::{
    Chunk, DownloadState, HttpState, Link, LinkId, LinkStatus, MediaItem, Package, PackageId,
    PackageList, SegmentBitmap, SegmentState, Transfer, Variant,
};
use rd_store::{Store, StoreError};
use url::Url;

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

fn item(source: &str, transfer: Transfer) -> MediaItem {
    MediaItem {
        source_url: url(source),
        title: "Title".to_owned(),
        file_name: "file.bin".to_owned(),
        size: Some(4_000_000),
        variants: vec![Variant {
            label: "best".to_owned(),
            transfer,
            height: Some(1080),
            bitrate: None,
            codecs: Some("avc1".to_owned()),
            container: "mp4".to_owned(),
            size: Some(4_000_000),
            audio_only: false,
        }],
        selected: 0,
        package_hint: None,
        headers: vec![("Referer".to_owned(), "https://site.example/".to_owned())],
        restricted: false,
    }
}

fn http_link(id: i64, chunks: Vec<Chunk>) -> Link {
    let source = format!("https://files.example/{id}.bin");
    Link {
        id: LinkId(id),
        item: item(&source, Transfer::Http { url: url(&source) }),
        status: LinkStatus::Paused,
        part_path: Some(PathBuf::from(format!("/downloads/{id}.bin.part"))),
        final_path: None,
        state: Some(DownloadState::Http(HttpState {
            final_url: Some(url("https://cdn.example/a.bin")),
            size: Some(4_000_000),
            etag: Some("\"abc\"".to_owned()),
            last_modified: None,
            chunks,
        })),
    }
}

fn sample_packages() -> Vec<Package> {
    let mut bitmap = SegmentBitmap::new(13);
    bitmap.set(0);
    bitmap.set(12);
    vec![
        Package {
            id: PackageId(1),
            name: "Unchecked".to_owned(),
            folder: PathBuf::from("/downloads/Unchecked"),
            list: PackageList::AddLinks,
            subfolder: Some(PathBuf::from("Live")),
            links: vec![Link {
                id: LinkId(10),
                item: item(
                    "https://site.example/v",
                    Transfer::Hls {
                        master_or_media: url("https://site.example/master.m3u8"),
                        variant_id: "720".to_owned(),
                    },
                ),
                status: LinkStatus::Online,
                part_path: None,
                final_path: None,
                state: None,
            }],
        },
        Package {
            id: PackageId(2),
            name: "Running".to_owned(),
            folder: PathBuf::from("/downloads/Running"),
            list: PackageList::Downloads,
            subfolder: None,
            links: vec![
                http_link(
                    20,
                    vec![
                        Chunk {
                            start: 0,
                            end: 2_000_000,
                            done: 2_000_000,
                        },
                        Chunk {
                            start: 2_000_000,
                            end: 4_000_000,
                            done: 512,
                        },
                    ],
                ),
                Link {
                    id: LinkId(21),
                    item: item(
                        "https://site.example/stream",
                        Transfer::Dash {
                            mpd: url("https://site.example/a.mpd"),
                            video: Some("v1".to_owned()),
                            audio: None,
                        },
                    ),
                    status: LinkStatus::Failed {
                        reason: "timeout".to_owned(),
                    },
                    part_path: Some(PathBuf::from("/downloads/stream.part")),
                    final_path: Some(PathBuf::from("/downloads/stream (2).mp4")),
                    state: Some(DownloadState::Segments(SegmentState { done: bitmap })),
                },
            ],
        },
    ]
}

fn reopen(path: &Path) -> Vec<Package> {
    Store::open(path).unwrap().load_packages().unwrap()
}

#[test]
fn packages_links_chunks_and_bitmaps_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    let packages = sample_packages();

    Store::open(&path)
        .unwrap()
        .save_packages(&packages)
        .unwrap();

    assert_eq!(reopen(&path), packages);
}

#[test]
fn saving_again_replaces_links_and_chunks_and_delete_removes_package() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    let mut packages = sample_packages();
    let mut store = Store::open(&path).unwrap();
    store.save_packages(&packages).unwrap();

    packages[1].links = vec![http_link(
        20,
        vec![Chunk {
            start: 0,
            end: 4_000_000,
            done: 9,
        }],
    )];
    store.save_packages(&packages[1..]).unwrap();
    assert_eq!(reopen(&path), packages);

    store.delete_package(PackageId(2)).unwrap();
    assert_eq!(reopen(&path), packages[..1]);
}

/// Saves the sample packages, then runs `sql` on the raw database (as a newer or broken version would).
fn saved_and_changed(sql: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    Store::open(&path)
        .unwrap()
        .save_packages(&sample_packages())
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(sql)
        .unwrap();
    (dir, path)
}

#[test]
fn unknown_protocol_from_newer_version_survives_load_and_save() {
    let (_dir, path) = saved_and_changed(
        r#"UPDATE links SET item = replace(item, '"protocol":"hls"', '"protocol":"torrent"') WHERE id = 10"#,
    );

    let loaded = reopen(&path);
    let transfer = &loaded[0].links[0].item.variants[0].transfer;
    assert_eq!(transfer.protocol(), "torrent");
    assert!(matches!(transfer, Transfer::Other { data, .. } if data["variant_id"] == "720"));

    Store::open(&path).unwrap().save_packages(&loaded).unwrap();
    assert_eq!(reopen(&path), loaded);
}

#[test]
fn unknown_status_from_newer_version_loads_as_unknown() {
    let (_dir, path) =
        saved_and_changed(r#"UPDATE links SET status = '{"status":"seeding"}' WHERE id = 10"#);

    assert_eq!(reopen(&path)[0].links[0].status, LinkStatus::Unknown);
}

#[test]
fn link_moved_to_another_package_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    let mut packages = sample_packages();
    let mut store = Store::open(&path).unwrap();
    store.save_packages(&packages).unwrap();

    let moved = packages[1].links.remove(0);
    packages[0].links.push(moved);
    store.save_packages(&packages[..1]).unwrap();
    store.save_packages(&packages[1..]).unwrap();

    assert_eq!(reopen(&path), packages);
}

#[test]
fn save_state_replaces_only_that_links_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    let mut packages = sample_packages();
    let mut store = Store::open(&path).unwrap();
    store.save_packages(&packages).unwrap();

    let mut bitmap = SegmentBitmap::new(13);
    bitmap.set(5);
    let segments = DownloadState::Segments(SegmentState { done: bitmap });
    let http = http_link(
        0,
        vec![Chunk {
            start: 0,
            end: 4_000_000,
            done: 3_000_000,
        }],
    )
    .state
    .unwrap();
    store.save_state(LinkId(21), &segments).unwrap();
    store.save_state(LinkId(20), &http).unwrap();

    packages[1].links[0].state = Some(http);
    packages[1].links[1].state = Some(segments);
    assert_eq!(reopen(&path), packages);
}

#[test]
fn update_links_writes_status_paths_and_state_and_skips_unstored_links() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    let mut packages = sample_packages();
    let mut store = Store::open(&path).unwrap();
    store.save_packages(&packages).unwrap();

    let link = &mut packages[1].links[0];
    link.status = LinkStatus::Finished;
    link.final_path = Some(PathBuf::from("/downloads/done.bin"));
    link.state = None;
    let unstored = http_link(99, Vec::new());
    store
        .update_links(&[packages[1].links[0].clone(), unstored])
        .unwrap();

    assert_eq!(reopen(&path), packages);
}

#[test]
fn post_processed_flag_survives_reopen_and_package_saves() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    let packages = sample_packages();
    let mut store = Store::open(&path).unwrap();
    store.save_packages(&packages).unwrap();

    store.mark_post_processed(PackageId(2)).unwrap();
    store.mark_post_processed(PackageId(77)).unwrap();
    store.save_packages(&packages).unwrap();
    drop(store);

    let reopened = Store::open(&path).unwrap();
    assert_eq!(
        reopened.post_processed().unwrap(),
        [PackageId(2)].into_iter().collect()
    );
}

#[test]
fn cookie_and_authorization_headers_are_not_stored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    let mut packages = sample_packages();
    packages[0].links[0].item.headers = vec![
        ("Referer".to_owned(), "https://site.example/".to_owned()),
        ("cookie".to_owned(), "session=secret".to_owned()),
        ("AUTHORIZATION".to_owned(), "Bearer secret".to_owned()),
    ];

    Store::open(&path)
        .unwrap()
        .save_packages(&packages)
        .unwrap();

    let raw: String = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT item FROM links WHERE id = 10", [], |row| row.get(0))
        .unwrap();
    assert!(!raw.contains("secret"));
    assert_eq!(
        reopen(&path)[0].links[0].item.headers,
        [("Referer".to_owned(), "https://site.example/".to_owned())]
    );
}

#[test]
fn corrupt_rows_are_reported_not_loaded() {
    let cases = [
        "PRAGMA foreign_keys = OFF; INSERT INTO links VALUES (99, 7, '{}', '{}', NULL, NULL)",
        "UPDATE segment_states SET segment_count = 100",
        "UPDATE packages SET list = 'trash' WHERE id = 1",
        "PRAGMA foreign_keys = OFF; DELETE FROM http_states",
    ];
    for sql in cases {
        let (_dir, path) = saved_and_changed(sql);

        let result = Store::open(&path).unwrap().load_packages();

        assert!(
            matches!(result, Err(StoreError::Corrupt(_))),
            "{sql}: {result:?}"
        );
    }
}

#[test]
fn database_from_newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .pragma_update(None, "user_version", 99)
        .unwrap();

    assert!(matches!(
        Store::open(&path),
        Err(StoreError::NewerSchema(99))
    ));
}

#[test]
fn opens_and_loads_ten_thousand_links_quickly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rd.db");
    let packages: Vec<Package> = (0..100)
        .map(|p| Package {
            id: PackageId(p),
            name: format!("Package {p}"),
            folder: PathBuf::from(format!("/downloads/{p}")),
            list: PackageList::Downloads,
            subfolder: None,
            links: (0..100)
                .map(|l| {
                    let chunks = (0..4)
                        .map(|c| Chunk {
                            start: c * 1000,
                            end: (c + 1) * 1000,
                            done: 10,
                        })
                        .collect();
                    http_link(p * 100 + l, chunks)
                })
                .collect(),
        })
        .collect();
    Store::open(&path)
        .unwrap()
        .save_packages(&packages)
        .unwrap();

    let started = Instant::now();
    let loaded = reopen(&path);
    let elapsed = started.elapsed();

    println!("open + load of 10,000 links: {elapsed:?}");
    assert_eq!(loaded.iter().map(|p| p.links.len()).sum::<usize>(), 10_000);
    // Debug builds are several times slower; the 50 ms budget (NFR) applies to release builds.
    let budget_ms = if cfg!(debug_assertions) { 500 } else { 50 };
    assert!(elapsed.as_millis() < budget_ms, "took {elapsed:?}");
}
