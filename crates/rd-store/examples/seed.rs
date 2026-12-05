//! Fills a data folder with synthetic packages for the NFR measurements (T17).
//!
//! `cargo run --release -p rd-store --example seed -- <data dir> [links]` writes `<data dir>/downloads.db`
//! with `links` links (default 10,000) in packages of 1 to 64 links, in mixed states. No link is queued
//! or running, so starting the app on it downloads nothing.

use std::error::Error;
use std::path::{Path, PathBuf};

use rd_core::{
    Link, LinkId, LinkStatus, MediaItem, Package, PackageId, PackageList, Transfer, Variant,
};
use rd_store::Store;
use url::Url;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().ok_or("usage: seed <data dir> [links]")?);
    let total: i64 = args.next().map_or(Ok(10_000), |text| text.parse())?;
    std::fs::create_dir_all(&dir)?;
    let packages = packages(&dir, total)?;
    let mut store = Store::open(&dir.join("downloads.db"))?;
    store.save_packages(&packages)?;
    // Finished packages would otherwise run the unpack step on start.
    for package in &packages {
        store.mark_post_processed(package.id)?;
    }
    println!(
        "{} packages, {total} links in {}",
        packages.len(),
        dir.display()
    );
    Ok(())
}

fn packages(dir: &Path, total: i64) -> Result<Vec<Package>, Box<dyn Error>> {
    let mut packages = Vec::new();
    let mut next_id = 1;
    let mut written = 0;
    while written < total {
        let number = i64::try_from(packages.len())?;
        // Sizes 1..=64, varied but deterministic.
        let count = (number * 37 % 64 + 1).min(total - written);
        let id = PackageId(next_id);
        next_id += 1;
        let name = format!("Package {number}");
        let folder = dir.join("downloads").join(&name);
        let list = if number % 10 == 9 {
            PackageList::AddLinks
        } else {
            PackageList::Downloads
        };
        let mut links = Vec::new();
        for _ in 0..count {
            links.push(link(LinkId(next_id), &folder, list)?);
            next_id += 1;
        }
        written += count;
        packages.push(Package {
            id,
            name,
            folder,
            list,
            subfolder: None,
            links,
        });
    }
    Ok(packages)
}

fn link(id: LinkId, folder: &Path, list: PackageList) -> Result<Link, Box<dyn Error>> {
    let source = Url::parse(&format!("https://files.example/{}.mp4", id.0))?;
    let size = 1_000_000 + id.0.unsigned_abs() * 7919 % 900_000_000;
    let file_name = format!("Video {}.mp4", id.0);
    let status = match (list, id.0 % 20) {
        (PackageList::AddLinks, _) => LinkStatus::Online,
        (_, 0..=9) => LinkStatus::Finished,
        (_, 10..=13) => LinkStatus::Paused,
        (_, 14..=16) => LinkStatus::Failed {
            reason: "HTTP 404".to_owned(),
        },
        _ => LinkStatus::Offline,
    };
    let final_path = matches!(status, LinkStatus::Finished).then(|| folder.join(&file_name));
    Ok(Link {
        id,
        item: MediaItem {
            source_url: source.clone(),
            title: file_name.clone(),
            file_name,
            size: Some(size),
            variants: vec![Variant {
                label: "1080p".to_owned(),
                transfer: Transfer::Http { url: source },
                height: Some(1080),
                bitrate: None,
                codecs: None,
                container: "mp4".to_owned(),
                size: Some(size),
                audio_only: false,
            }],
            selected: 0,
            package_hint: None,
            headers: Vec::new(),
            restricted: false,
        },
        status,
        part_path: None,
        final_path,
        state: None,
    })
}
