// Marks helper fns as test code, so `allow-unwrap-in-tests` covers them too.
#![cfg(test)]
#![cfg(unix)]
//! Site accounts through the `Core` handle (04 Y5), against a fake yt-dlp and a fake home folder;
//! no network.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rd_app::core::{AccountInput, AccountView, Command, Core, CoreConfig, Snapshot, build_core};
use rd_core::{AccountId, Browser, LinkStatus, Settings};
use rd_ytdlp::{CheckProblem, CookieProblem, Releases};
use url::Url;

const MARKER: &str = "SECRETMARKER4711";
const LOGIN_NEEDED: &str = "ERROR: [youtube] abc: Sign in to confirm your age. This video may be \
inappropriate for some users. Use --cookies-from-browser or --cookies for the authentication.";
const REJECTED: &str =
    "WARNING: [youtube] The provided YouTube account cookies are no longer valid.";

/// `-J` succeeds only with cookies; signed out the video needs a login.
fn login_gate() -> String {
    format!(
        r#"[ -n "$cookies" ] && cat "$dir/video.json" && exit 0
echo '{LOGIN_NEEDED}' >&2; exit 1"#
    )
}

/// `-J` needs a login; cookies starting with `rejected` are rejected from then on (also by the check
/// probe), others work.
fn rejecting(rejected: &str) -> String {
    format!(
        r#"case "$cookies" in
  {rejected}*) echo '{REJECTED}' >&2; touch "$dir/rejected-$cookies";;
  ?*) cat "$dir/video.json"; exit 0;;
esac
echo '{LOGIN_NEEDED}' >&2; exit 1"#
    )
}

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    /// A fake yt-dlp that writes each call's arguments to its own `calls/` file. The check probe
    /// finds login cookies whenever cookies are passed (they may be rejected, see [`rejecting`]) and
    /// takes 2 s while a `slow` file exists, `-J` runs `resolve`, and a download writes `media.mp4`
    /// where `-o` points. The home folder has Chrome's and Firefox's data folders.
    fn new(resolve: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../rd-ytdlp/tests/fixtures/video.json"
        );
        std::fs::copy(fixture, dir.path().join("video.json")).unwrap();
        std::fs::create_dir(dir.path().join("calls")).unwrap();
        for browser in ["Google/Chrome", "Firefox/Profiles"] {
            let data = dir
                .path()
                .join("home/Library/Application Support")
                .join(browser);
            std::fs::create_dir_all(data).unwrap();
        }
        let script = format!(
            r#"#!/bin/sh
case " $* " in *" --version "*) echo 2026.01.01; exit 0;; esac
dir="$(dirname "$0")"
printf '%s\n' "$@" > "$(mktemp "$dir/calls/call.XXXXXX")"
cookies=""; out=""; prev=""
for a in "$@"; do
  case "$prev" in --cookies|--cookies-from-browser) cookies="$a";; -o) out="$a";; esac
  prev="$a"
done
case " $* " in
  *" :ythis "*)
    [ -f "$dir/slow" ] && sleep 2
    [ -n "$cookies" ] && echo '[debug] [youtube] Found YouTube account cookies' >&2
    [ -f "$dir/rejected-$cookies" ] && echo '{REJECTED}' >&2
    touch "$dir/probed"; exit 0;;
  *" -J "*) {resolve};;
esac
file="${{out%.*}}.mp4"; echo video > "$file"; echo "rdpath $file"
"#
        );
        let ytdlp = dir.path().join("yt-dlp");
        std::fs::write(&ytdlp, script).unwrap();
        std::fs::set_permissions(&ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();
        let settings = Settings {
            download_folder: dir.path().join("downloads"),
            click_n_load: false,
            ytdlp_path: Some(ytdlp),
            ytdlp_release_checked: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            ),
            ..Settings::default()
        };
        rd_store::save_settings(&dir.path().join("settings.toml"), &settings).unwrap();
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    async fn core(&self) -> Core {
        let nowhere = Url::parse("http://127.0.0.1:9/").unwrap();
        let config = CoreConfig {
            cnl_port: 0,
            releases: Releases::new(nowhere.clone(), nowhere),
            home: Some(self.path().join("home")),
            ..CoreConfig::in_dir(self.path())
        };
        build_core(config).await.unwrap()
    }

    /// Every yt-dlp call so far (not `--version`), in no particular order.
    fn calls(&self) -> Vec<Vec<String>> {
        let mut calls = Vec::new();
        for entry in std::fs::read_dir(self.path().join("calls")).unwrap() {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            calls.push(text.lines().map(str::to_owned).collect());
        }
        calls
    }

    /// The `-J` calls for `url`.
    fn resolves(&self, url: &str) -> Vec<Vec<String>> {
        let is_resolve =
            |call: &Vec<String>| call.iter().any(|a| a == "-J") && call.contains(&url.to_owned());
        self.calls().into_iter().filter(is_resolve).collect()
    }

    fn probes(&self) -> usize {
        let is_probe = |call: &Vec<String>| call.iter().any(|a| a == ":ythis");
        self.calls().into_iter().filter(is_probe).count()
    }

    fn downloads(&self) -> Vec<Vec<String>> {
        let is_download = |call: &Vec<String>| call.iter().any(|a| a == "-o");
        self.calls().into_iter().filter(is_download).collect()
    }
}

/// The value after `--cookies-from-browser` or `--cookies`.
fn cookies(call: &[String]) -> Option<&str> {
    call.windows(2)
        .find(|pair| pair[0] == "--cookies-from-browser" || pair[0] == "--cookies")
        .map(|pair| pair[1].as_str())
}

async fn snapshot_when(core: &Core, done: impl Fn(&Snapshot) -> bool) -> Arc<Snapshot> {
    let mut snapshots = core.watch();
    let waited = tokio::time::timeout(
        Duration::from_secs(10),
        snapshots.wait_for(|snapshot: &Arc<Snapshot>| done(snapshot)),
    )
    .await;
    match waited {
        Ok(Ok(snapshot)) => Arc::clone(&snapshot),
        _ => panic!("timed out: {:#?}", core.snapshot()),
    }
}

fn account(snapshot: &Snapshot, id: AccountId) -> Option<&AccountView> {
    snapshot.accounts.iter().find(|view| view.account.id == id)
}

fn add_browser(core: &Core, id: AccountId, browser: Browser, profile: &str) {
    core.send(Command::AddAccount {
        id,
        site: "youtube".to_owned(),
        input: AccountInput::Browser {
            browser,
            profile: Some(profile.to_owned()),
        },
    });
}

/// Adds a browser account and waits for its check.
async fn add_checked(core: &Core, browser: Browser, profile: &str) -> AccountId {
    let id = AccountId::generate();
    add_browser(core, id, browser, profile);
    snapshot_when(core, |s| {
        account(s, id).is_some_and(|view| view.state.is_some() && !view.checking)
    })
    .await;
    id
}

/// Polls up to 5 s, for what the snapshot does not show (fake yt-dlp calls, files).
async fn eventually(done: impl Fn() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out");
}

/// Adds `url` and waits until it is on the Add links page.
async fn add_link(core: &Core, url: &str) {
    core.send(Command::AddText {
        text: url.to_owned(),
        deep_analyse: false,
    });
    snapshot_when(core, |s| {
        s.resolving.is_empty() && s.packages.iter().flat_map(|p| &p.links).count() > 0
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_added_browser_account_is_checked_and_shown_with_its_state() {
    let setup = Setup::new(&login_gate());
    let core = setup.core().await;

    let id = add_checked(&core, Browser::Chrome, "Profile 1").await;

    let snapshot = core.snapshot();
    let view = account(&snapshot, id).unwrap();
    assert_eq!(view.state.unwrap().result, Ok(()));
    assert!(view.keychain_prompt);
    assert!(!view.checking);
    assert_eq!(snapshot.bad_accounts(), 0);
    let probe = setup
        .calls()
        .into_iter()
        .find(|call| call.contains(&":ythis".to_owned()))
        .unwrap();
    assert_eq!(cookies(&probe), Some("chrome:Profile 1"));
    core.shutdown().await;
    let saved = rd_store::load_settings(&setup.path().join("settings.toml")).unwrap();
    assert_eq!(saved.accounts.len(), 1);
    assert_eq!(saved.accounts[0].id, id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_imported_cookie_file_is_kept_privately_and_deleted_with_the_account() {
    let setup = Setup::new(&login_gate());
    let core = setup.core().await;
    let original = setup.path().join("export.txt");
    std::fs::write(
        &original,
        format!(
            "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tLOGIN_INFO\t{MARKER}\n"
        ),
    )
    .unwrap();
    let id = AccountId::generate();

    core.send(Command::AddAccount {
        id,
        site: "youtube".to_owned(),
        input: AccountInput::CookieFile(original.clone()),
    });
    let snapshot =
        snapshot_when(&core, |s| account(s, id).is_some_and(|v| v.state.is_some())).await;

    let master: PathBuf = setup.path().join(format!("accounts/{id}.cookies.txt"));
    let mode = std::fs::metadata(&master).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(
        account(&snapshot, id).unwrap().state.unwrap().result,
        Ok(())
    );
    let shown = format!("{snapshot:?}");
    assert!(!shown.contains(MARKER));
    assert!(!shown.contains(&master.display().to_string()));
    assert!(original.exists());

    core.send(Command::RemoveAccount(id));
    snapshot_when(&core, |s| s.accounts.is_empty()).await;

    assert!(!master.exists());
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_moved_account_is_tried_first() {
    let setup = Setup::new(&login_gate());
    let core = setup.core().await;
    add_checked(&core, Browser::Chrome, "One").await;
    let second = add_checked(&core, Browser::Firefox, "Two").await;
    let (before, after) = (
        "https://www.youtube.com/watch?v=one",
        "https://www.youtube.com/watch?v=two",
    );
    add_link(&core, before).await;

    core.send(Command::MoveAccount {
        id: second,
        up: true,
    });
    core.send(Command::AddText {
        text: after.to_owned(),
        deep_analyse: false,
    });
    snapshot_when(&core, |s| {
        s.resolving.is_empty() && s.accounts[0].account.id == second
    })
    .await;
    // The second link may be a duplicate of the first one (same video), so wait for its calls.
    for _ in 0..100 {
        if setup.resolves(after).len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let retried_with = |url| {
        let calls = setup.resolves(url);
        assert_eq!(calls.len(), 2, "{calls:?}");
        calls
            .iter()
            .filter_map(|call| cookies(call).map(str::to_owned))
            .collect::<Vec<_>>()
    };
    assert_eq!(retried_with(before), ["chrome:One"]);
    assert_eq!(retried_with(after), ["firefox:Two"]);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_cookies_mark_the_account_bad_check_it_again_and_skip_it_after() {
    let setup = Setup::new(&rejecting("chrome:"));
    let core = setup.core().await;
    let id = add_checked(&core, Browser::Chrome, "Profile 1").await;
    let first = "https://www.youtube.com/watch?v=one";

    add_link(&core, first).await;
    let snapshot = snapshot_when(&core, |s| s.bad_accounts() == 1).await;

    let link = &snapshot.packages[0].links[0];
    assert_eq!(link.login_failed, Some(CookieProblem::Rejected));
    assert!(matches!(link.status, LinkStatus::Failed { .. }), "{link:?}");
    let state = account(&snapshot, id).unwrap().state.unwrap();
    assert_eq!(
        state.result,
        Err(CheckProblem::Cookies(CookieProblem::Rejected))
    );
    // R7: an account that failed in use is checked again; the check sees the rejection too.
    eventually(|| setup.probes() == 2).await;
    let snapshot = snapshot_when(&core, |s| !s.accounts[0].checking).await;
    assert_eq!(snapshot.bad_accounts(), 1);

    let second = "https://www.youtube.com/watch?v=two";
    core.send(Command::AddText {
        text: second.to_owned(),
        deep_analyse: false,
    });
    snapshot_when(&core, |s| {
        s.packages.iter().flat_map(|p| &p.links).count() == 2
    })
    .await;

    let calls = setup.resolves(second);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(cookies(&calls[0]), None);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_account_a_link_needed_is_used_by_its_download_after_a_restart() {
    let setup = Setup::new(&login_gate());
    let core = setup.core().await;
    let id = add_checked(&core, Browser::Chrome, "Profile 1").await;
    add_link(&core, "https://www.youtube.com/watch?v=one").await;
    core.shutdown().await;

    let core = setup.core().await;
    let snapshot = snapshot_when(&core, |s| !s.packages.is_empty()).await;
    assert_eq!(snapshot.packages[0].links[0].via_account, Some(id));
    core.send(Command::StartPending {
        packages: vec![snapshot.packages[0].id],
        paused: false,
    });
    snapshot_when(&core, |s| {
        s.packages[0].links[0].status == LinkStatus::Finished
    })
    .await;

    let downloads = setup.downloads();
    assert_eq!(downloads.len(), 1, "{downloads:?}");
    assert_eq!(cookies(&downloads[0]), Some("chrome:Profile 1"));
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disabled_account_is_never_used() {
    let setup = Setup::new(&login_gate());
    let core = setup.core().await;
    let id = add_checked(&core, Browser::Chrome, "Profile 1").await;
    core.send(Command::EnableAccount { id, enabled: false });
    let url = "https://www.youtube.com/watch?v=one";

    add_link(&core, url).await;

    let calls = setup.resolves(url);
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(cookies(&calls[0]), None);
    assert!(!core.snapshot().accounts[0].account.enabled);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_account_is_used_once_the_first_ones_cookies_were_rejected() {
    let setup = Setup::new(&rejecting("chrome:"));
    let core = setup.core().await;
    add_checked(&core, Browser::Chrome, "One").await;
    add_checked(&core, Browser::Firefox, "Two").await;
    let (first, second) = (
        "https://www.youtube.com/watch?v=one",
        "https://www.youtube.com/watch?v=two",
    );

    add_link(&core, first).await;
    snapshot_when(&core, |s| s.bad_accounts() == 1).await;
    core.send(Command::AddText {
        text: second.to_owned(),
        deep_analyse: false,
    });
    eventually(|| setup.resolves(second).len() == 2).await;

    let with_cookies: Vec<_> = setup
        .resolves(second)
        .iter()
        .filter_map(|call| cookies(call).map(str::to_owned))
        .collect();
    assert_eq!(with_cookies, ["firefox:Two"]);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_from_the_ui_keep_the_cores_account_list() {
    let setup = Setup::new(&login_gate());
    let core = setup.core().await;
    let stale = core.snapshot().settings.as_ref().clone();
    let id = add_checked(&core, Browser::Chrome, "Profile 1").await;

    core.send(Command::SetSettings(Box::new(Settings {
        max_parallel_downloads: 7,
        ..stale
    })));
    let snapshot = snapshot_when(&core, |s| s.settings.max_parallel_downloads == 7).await;

    assert_eq!(snapshot.accounts.len(), 1);
    assert_eq!(snapshot.settings.accounts[0].id, id);
    core.shutdown().await;
    let saved = rd_store::load_settings(&setup.path().join("settings.toml")).unwrap();
    assert_eq!(saved.accounts.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_removed_during_its_check_gets_no_state_and_can_be_added_again() {
    let setup = Setup::new(&login_gate());
    let core = setup.core().await;
    std::fs::write(setup.path().join("slow"), "").unwrap();
    let id = AccountId::generate();
    add_browser(&core, id, Browser::Chrome, "Profile 1");
    snapshot_when(&core, |s| account(s, id).is_some_and(|v| v.checking)).await;

    core.send(Command::RemoveAccount(id));
    snapshot_when(&core, |s| s.accounts.is_empty()).await;
    eventually(|| setup.path().join("probed").exists()).await;
    std::fs::remove_file(setup.path().join("slow")).unwrap();
    add_browser(&core, id, Browser::Chrome, "Profile 1");
    let snapshot = snapshot_when(&core, |s| {
        account(s, id).is_some_and(|v| v.state.is_some() && !v.checking)
    })
    .await;

    assert_eq!(snapshot.accounts.len(), 1);
    assert_eq!(setup.probes(), 2);
    core.shutdown().await;
}
