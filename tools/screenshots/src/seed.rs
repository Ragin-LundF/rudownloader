//! Fake data for the screenshots: invented package names, example.com/example.org hosts only.
//! Written through the store API like `crates/rd-store/examples/seed.rs`, so the app loads it as usual.

use std::error::Error;
use std::path::Path;

use rd_core::{
    Account, AccountId, AccountSource, Browser, FinishedCleanup, Language, Link, LinkId, LinkStatus, MediaItem, Package, PackageId,
    PackageList, Settings, Theme, Transfer, Variant,
};
use rd_store::Store;
use serde_json::{Map, Value, json};
use url::Url;

use crate::demo_downloader::PROTOCOL;

const MB: u64 = 1_000_000;

pub fn settings(language: Language, theme: Theme) -> Settings {
    Settings {
        download_folder: SHOWN_FOLDER.into(),
        language,
        theme,
        speed_limit_enabled: true,
        speed_limit_bytes_per_sec: 25 * MB,
        ytdlp_enabled: false,
        click_n_load: false,
        finished_cleanup: FinishedCleanup::Never,
        ..Settings::default()
    }
}

/// The download folder the screenshots show. It is never created: queued links get their part files
/// in `data_dir` instead, so the app writes nothing outside the temp folder.
pub const SHOWN_FOLDER: &str = "/Users/demo/Downloads";

/// Writes `downloads.db` in `data_dir`. Queued links use the demo protocol, so the app "downloads"
/// three of them at once (max 3 parallel, 2 per host) and queues the rest.
pub fn store(data_dir: &Path) -> Result<(), Box<dyn Error>> {
    let mut seeder = Seeder {
        folder: Path::new(SHOWN_FOLDER),
        parts: &data_dir.join("parts"),
        next_id: 1,
        packages: Vec::new(),
    };
    seeder.downloads()?;
    seeder.add_links()?;
    let mut store = Store::open(&data_dir.join("downloads.db"))?;
    store.save_packages(&seeder.packages)?;
    for package in &seeder.packages {
        let done = package
            .links
            .iter()
            .all(|link| link.status == LinkStatus::Finished);
        if done {
            store.mark_post_processed(package.id)?;
        }
    }
    Ok(())
}

struct Seeder<'a> {
    folder: &'a Path,
    parts: &'a Path,
    next_id: i64,
    packages: Vec<Package>,
}

/// One file of a package: name, size, status, progress and rate of the demo download.
struct File<'a> {
    name: &'a str,
    size: u64,
    status: LinkStatus,
    done: f64,
    rate: u64,
}

fn file(name: &str, size_mb: u64, status: LinkStatus) -> File<'_> {
    File {
        name,
        size: size_mb * MB,
        status,
        done: 0.0,
        rate: 0,
    }
}

fn running(name: &str, size_mb: u64, done: f64, rate_mb: f64) -> File<'_> {
    File {
        done,
        rate: (rate_mb * MB as f64) as u64,
        ..file(name, size_mb, LinkStatus::Queued)
    }
}

fn failed(reason: &str) -> LinkStatus {
    LinkStatus::Failed {
        reason: reason.to_owned(),
    }
}

impl Seeder<'_> {
    fn downloads(&mut self) -> Result<(), Box<dyn Error>> {
        use LinkStatus::{Finished, Offline, Paused, Queued};
        self.package(
            "Conference talks – Day 2",
            "media.example.org",
            vec![
                running("keynote-opening.mp4", 1_840, 0.72, 4.6),
                running("talk-02-quiet-interfaces.mp4", 960, 0.28, 3.1),
                file("talk-03-offline-first.mp4", 1_120, Queued),
                file("talk-04-closing-panel.mp4", 1_460, Queued),
            ],
        )?;
        self.package(
            "Field recordings 2026",
            "files.example.com",
            vec![running("field-recordings-2026.zip", 2_150, 0.46, 3.8)],
        )?;
        self.package(
            "Sample project assets",
            "cdn.example.com",
            vec![
                file("assets.part1.rar", 500, Paused),
                file("assets.part2.rar", 500, Paused),
                file("assets.part3.rar", 212, Paused),
            ],
        )?;
        self.package(
            "Night sky timelapse",
            "video.example.org",
            vec![
                file("night-sky-4k.mp4", 3_300, failed("HTTP 503 after 3 tries")),
                file("night-sky-making-of.mp4", 410, Offline),
            ],
        )?;
        self.package(
            "Holiday photos (backup)",
            "files.example.com",
            vec![file("holiday-photos.zip", 742, Finished)],
        )
    }

    fn add_links(&mut self) -> Result<(), Box<dyn Error>> {
        let video = Url::parse("https://video.example.org/watch/open-lecture-12")?;
        let item = self.item(
            &video,
            "Open lecture 12: Building calm software",
            "Open lecture 12.mp4",
            lecture_variants(&video)?,
        );
        let id = self.id();
        self.push(
            "Open lecture 12",
            PackageList::AddLinks,
            vec![link(id, item, LinkStatus::Online)],
        );
        let mut links = Vec::new();
        for (name, size_mb) in [
            ("product-shots-a.zip", 312),
            ("product-shots-b.zip", 298),
            ("product-shots-readme.txt", 1),
        ] {
            let url = Url::parse(&format!("https://cdn.example.com/samples/{name}"))?;
            let variants = vec![demo_variant("file", &url, size_mb * MB, ext(name))];
            let item = self.item(&url, name, name, variants);
            links.push(link(self.id(), item, LinkStatus::Online));
        }
        let gone = Url::parse("https://files.example.com/old/press-kit-2019.zip")?;
        let item = self.item(
            &gone,
            "press-kit-2019.zip",
            "press-kit-2019.zip",
            Vec::new(),
        );
        links.push(link(self.id(), item, LinkStatus::Offline));
        self.push("Product photos (sample set)", PackageList::AddLinks, links);
        Ok(())
    }

    fn package(&mut self, name: &str, host: &str, files: Vec<File>) -> Result<(), Box<dyn Error>> {
        let folder = self.folder.join(name);
        let mut links = Vec::new();
        for file in files {
            let url = Url::parse(&format!("https://{host}/d/{}", file.name))?;
            let mut variant = demo_variant("original", &url, file.size, ext(file.name));
            if let Transfer::Other { data, .. } = &mut variant.transfer {
                data.insert("done".to_owned(), json!(file.done));
                data.insert("rate".to_owned(), json!(file.rate));
            }
            let item = self.item(&url, file.name, file.name, vec![variant]);
            let finished = file.status == LinkStatus::Finished;
            let mut link = link(self.id(), item, file.status);
            if finished {
                link.final_path = Some(folder.join(file.name));
            } else {
                link.part_path = Some(self.parts.join(format!("{}.part", file.name)));
            }
            links.push(link);
        }
        self.push_in(name, folder, PackageList::Downloads, links);
        Ok(())
    }

    fn item(&self, url: &Url, title: &str, file_name: &str, variants: Vec<Variant>) -> MediaItem {
        MediaItem {
            source_url: url.clone(),
            title: title.to_owned(),
            file_name: file_name.to_owned(),
            size: variants.first().and_then(|variant| variant.size),
            variants,
            selected: 0,
            package_hint: None,
            headers: Vec::new(),
            restricted: false,
        }
    }

    fn push(&mut self, name: &str, list: PackageList, links: Vec<Link>) {
        let folder = self.folder.join(name);
        self.push_in(name, folder, list, links);
    }

    fn push_in(
        &mut self,
        name: &str,
        folder: std::path::PathBuf,
        list: PackageList,
        links: Vec<Link>,
    ) {
        let id = PackageId(self.id());
        self.packages.push(Package {
            id,
            name: name.to_owned(),
            folder,
            list,
            subfolder: None,
            links,
        });
    }

    fn id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }
}

fn link(id: i64, item: MediaItem, status: LinkStatus) -> Link {
    Link {
        id: LinkId(id),
        item,
        status,
        part_path: None,
        final_path: None,
        state: None,
    }
}

fn lecture_variants(url: &Url) -> Result<Vec<Variant>, Box<dyn Error>> {
    let video = |label: &str, height: u32, mbit: f64, size_mb: u64| Variant {
        height: Some(height),
        bitrate: Some((mbit * 1e6) as u64),
        codecs: Some("avc1, mp4a".to_owned()),
        ..demo_variant(label, url, size_mb * MB, "mp4")
    };
    let audio = Variant {
        bitrate: Some(128_000),
        codecs: Some("mp4a".to_owned()),
        audio_only: true,
        ..demo_variant("Audio", url, 57 * MB, "m4a")
    };
    Ok(vec![
        video("2160p", 2160, 16.8, 7_420),
        video("1080p", 1080, 6.2, 2_730),
        video("720p", 720, 3.1, 1_370),
        audio,
    ])
}

fn demo_variant(label: &str, url: &Url, size: u64, container: &str) -> Variant {
    let mut data = Map::new();
    data.insert("url".to_owned(), Value::String(url.to_string()));
    Variant {
        label: label.to_owned(),
        transfer: Transfer::Other {
            protocol: PROTOCOL.to_owned(),
            data,
        },
        height: None,
        bitrate: None,
        codecs: None,
        container: container.to_owned(),
        size: Some(size),
        audio_only: false,
    }
}

fn ext(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, ext)| ext)
}

/// Fake YouTube accounts for the Accounts shots: Chrome works, Firefox's login was rejected, a
/// cookies.txt was never checked, and (`with_safari`) Safari lacks Full Disk Access. Only names are
/// stored; no cookie file is written, and the checks run against [`FAKE_YTDLP`].
pub fn accounts(with_safari: bool) -> Vec<Account> {
    let browser = |browser: Browser, profile: Option<&str>| AccountSource::Browser {
        browser,
        profile: profile.map(str::to_owned),
    };
    let mut sources = vec![
        browser(Browser::Chrome, Some("Default")),
        browser(Browser::Firefox, None),
        AccountSource::CookieFile {
            file_name: "youtube-cookies.txt".to_owned(),
        },
    ];
    if with_safari {
        sources.push(browser(Browser::Safari, None));
    }
    sources
        .into_iter()
        .map(|source| Account {
            id: AccountId::generate(),
            site: "youtube".to_owned(),
            enabled: true,
            source,
            label: None,
        })
        .collect()
}

/// Stands in for yt-dlp in the account checks (`rd_ytdlp::check_account` reads only stderr and the
/// exit code): Chrome is signed in, Firefox's cookies were rotated, anything else fails.
pub const FAKE_YTDLP: &str = r#"#!/bin/sh
case "$*" in
  *--version*) echo 2026.11.23; exit 0 ;;
  *"--cookies-from-browser chrome"*) echo "[debug] [youtube] Found YouTube account cookies" >&2; exit 0 ;;
  *"--cookies-from-browser firefox"*) echo "WARNING: [youtube] The provided YouTube account cookies are no longer valid." >&2; exit 0 ;;
esac
echo "ERROR: offline demo" >&2
exit 1
"#;

/// A fake home in `home`: Chrome and Firefox data folders (so the dialog lists them, R12) and a
/// Safari cookie file nobody may open, which the app reads as "needs Full Disk Access" (R10).
pub fn home(home: &Path) -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt;
    let support = home.join("Library/Application Support");
    std::fs::create_dir_all(support.join("Google/Chrome/Default"))?;
    std::fs::create_dir_all(support.join("Firefox/Profiles"))?;
    let safari = home.join("Library/Cookies");
    std::fs::create_dir_all(&safari)?;
    let cookies = safari.join("Cookies.binarycookies");
    // The home is shared by all shots: an earlier one may have made it already.
    if !cookies.exists() {
        std::fs::write(&cookies, b"")?;
        std::fs::set_permissions(&cookies, std::fs::Permissions::from_mode(0o000))?;
    }
    Ok(())
}
