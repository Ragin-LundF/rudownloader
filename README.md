# RuDownloader

A fast, native download manager for macOS on Apple Silicon, written in Rust.

Paste a link, or a whole page of text. RuDownloader finds the real files behind it: direct downloads,
video streams, archives split into parts. You pick what you want, and it downloads them in parallel,
resumes after a restart and unpacks the archives when they are done. It takes its ideas from
JDownloader 2, without the Java start-up time and memory use.

![Downloads, dark theme](docs/screenshots/downloads-dark.png)

> **Status:** the first version (MVP) is complete, with YouTube account support.
> macOS on Apple Silicon only, for now.

## Features

- **Finds the files behind a link.** Paste text, drop a `.txt` file or accept a clipboard suggestion.
  RuDownloader checks every link before anything downloads:
  - plain file links (it reads the name and size from the server)
  - page scan: web pages are searched for video, audio and archive links. "Deep analyse" also
    follows links one level further.
  - HLS and DASH streams, with a quality choice. Clear-key AES-128 HLS works. DRM-protected streams
    are marked as such and never downloaded.
  - MagentaMusik concert pages (built in)
  - YouTube and the many other sites [yt-dlp](https://github.com/yt-dlp/yt-dlp) supports (optional)
- **Chunked downloads with resume.** Up to 16 connections per file (default 4). Downloads continue
  after a pause, a crash or a restart without fetching finished bytes again. Failed transfers are
  retried with backoff.
- **Speed limit.** One global limit, set with one click in the header. It changes while downloads
  run.
- **Click'n'Load.** Pages that offer Click'n'Load v2 can send their links to the app. The links land
  on the Add links page and never start by themselves.
- **Clipboard watch** (off by default). A copied link shows up as a suggestion. Nothing is added
  until you click "Add".
- **Automatic extraction.** ZIP, 7z and RAR (v4/v5), also split archives (`.part1.rar`, `.r00`,
  `.7z.001`, `.zip.001`). A password list is tried in order and kept in the macOS keychain.
- **YouTube account.** For age-restricted, members-only or "confirm you are not a bot" videos,
  RuDownloader can use your YouTube login from Chrome, Brave, Edge, Firefox or Safari, or from a
  `cookies.txt` file. The login is only used when a video needs it, and never leaves your Mac.
  Several accounts are tried in your order; a failing account is marked and skipped.
- **Clean up finished downloads.** One button removes completed packages from the list, with Undo,
  or let the app do it when a package finishes or when it starts. Files always stay on disk.
- **English and German.**
- **Light and dark themes**, or follow the system.
- **Local-address protection.** Links that a page scan or a site extractor *finds* may not reach
  your Mac or your local network (localhost, private and link-local addresses, `.local` names and
  similar). They show as "Blocked: local address" with an "Allow anyway" button. Links you type,
  paste, drop or send with Click'n'Load are never blocked.
- **Keyboard first.** Every main action has a shortcut (see below).

## Screenshots

All screenshots show invented data.

| | |
|---|---|
| ![Downloads, light theme](docs/screenshots/downloads-light.png) | ![Add links with a video card](docs/screenshots/add-links.png) |
| Downloads in the light theme, with the details panel | Add links: pick a quality, then start |
| ![Settings](docs/screenshots/settings.png) | ![Settings in German](docs/screenshots/settings-de.png) |
| Settings, grouped and searchable | The same in German |
| ![Accounts](docs/screenshots/accounts.png) | ![Add account](docs/screenshots/accounts-add.png) |
| Accounts with their state | Adding a YouTube login from the browser |

## Requirements

- macOS 11 (Big Sur) or later
- A Mac with Apple Silicon (M1 or later). There is no Intel build.

## Install

### From the .dmg

1. Open `RuDownloader.dmg` and drag **RuDownloader** to your Applications folder.
2. The app is only ad-hoc signed (no Apple Developer ID yet), so macOS blocks the first start.
   Open it once, then go to **System Settings → Privacy & Security** and click **Open Anyway**.

There are no published releases yet. Until then, build the `.dmg` yourself (next section). CI builds
one for every `v*` tag.

### Build from source

You need the Rust toolchain ([rustup](https://rustup.rs)) and the Xcode Command Line Tools
(`xcode-select --install`). The repository pins the Rust version in `rust-toolchain.toml`; rustup
installs it on first use.

```sh
git clone https://github.com/Ragin-LundF/rudownloader.git
cd rudownloader

cargo run --release -p rd-app       # run the app
./scripts/bundle-macos.sh           # or build target/bundle/RuDownloader.app and RuDownloader.dmg
```

The app keeps its data in `~/Library/Application Support/RuDownloader`. To try it with a separate
data folder, set `RD_DATA_DIR`:

```sh
RD_DATA_DIR=.dev-data cargo run -p rd-app
```

RustRover users find the same as run configurations in `.run/` ("RuDownloader (dev data)" uses
`RD_DATA_DIR`).

## Optional tools

RuDownloader works without any of them. Each one adds something:

| Tool | What it adds | How to get it |
|---|---|---|
| [yt-dlp](https://github.com/yt-dlp/yt-dlp) | YouTube and many other video sites | The app can install it for you (Settings → Tools). It downloads the official release from GitHub and checks it against the published SHA-256. A copy from Homebrew or your `PATH` works too. |
| [ffmpeg](https://ffmpeg.org) | Joins HLS/DASH video and audio into one file | `brew install ffmpeg` |
| [deno](https://deno.com) | The JavaScript runtime yt-dlp needs for full YouTube support | `brew install deno` |

## Keyboard shortcuts

Press `?` in the app to see this list.

| Action | Keys |
|---|---|
| Add links | `N` |
| Pages | `⌘ 1` … `⌘ 4` |
| Select row | `↑` `↓` or `j` `k` |
| Expand / collapse package | `→` `←` |
| Pause or resume, retry | `Space` |
| Open folder | `Enter` |
| Remove (with Undo) | `Delete` |
| Actions menu | `Shift F10` |
| Filter | `/` |
| Switch theme | `T` |
| Shortcuts | `?` |
| Check pasted links | `Enter` |
| Close, clear the paste box | `Esc` |

## Privacy and security

- **No telemetry.** No analytics, no crash reports, no tracking, no ads. The app connects only to
  the links you add, with one exception: when the yt-dlp backend is on, it checks once a day whether a
  new yt-dlp release is out (GitHub API), and installs one only when you ask.
- **Passwords in the keychain.** The archive password list is stored in the macOS keychain, not in
  the settings file.
- **Click'n'Load is local only.** The server listens on `127.0.0.1:9666`, never on the network.
  Any web page you visit can reach it, so it can do one thing only: put links on the Add links page.
  It cannot start downloads or choose a folder. You can turn it off in Settings.
- **Local-address protection** for links found on pages (see Features).
- **Careful with files.** File names from servers and archives are cleaned (no `..`, no absolute
  paths), and extraction refuses entries that would land outside the target folder.
- **TLS always on.** HTTPS uses rustls with the system's root certificates; there is no switch to
  skip certificate checks.
- **External tools without a shell.** yt-dlp and ffmpeg run with argument lists, never through a
  shell.

## Performance

Measured on an Apple Silicon Mac with a release build and a window of 1280 × 800 (median of 5 runs).
"10,000 links" is a synthetic list in 308 packages.

| What | Empty list | 10,000 links |
|---|---|---|
| Start to first frame | 132 ms | 150 ms |
| Memory when idle (`footprint`) | 57 MB | 79 MB |
| CPU when idle | 0.0 % | 0.0 % |
| Frame time while scrolling | 0.1 ms | 0.2 ms (95th percentile) |

To be fair about it:

- With **10 downloads running** (1 connection each), memory is 216–228 MB footprint, of which the
  app's own heap is 66–70 MB. The rest is mostly graphics memory.
- Graphics memory (115–141 MB while the window redraws) was measured with the screen locked, so
  without the window server's normal setup. It may be lower in normal use; that is not verified yet.
- The very first start of a fresh build took about 0.7 s while macOS checked the new binary.
- A single 512 MiB download from a local test server (4 connections) reached about 28 Gbit/s. That
  is loopback, not the internet: your connection is the limit in practice.

## How it compares

RuDownloader is young. JDownloader 2 has had many years to grow, and it is ahead in several areas.

| | RuDownloader | JDownloader 2 | Motrix | Downie |
|---|---|---|---|---|
| App type | Native (Rust) | Java | Electron | Mac app |
| Start-up / idle memory | 132–150 ms / 57–79 MB (measured above) | – | – | – |
| Link detection, page scan | ✓ | ✓ LinkGrabber, ~680 crawler plugins | partial (URL resolver plugins) | – |
| YouTube and video sites | ✓ via yt-dlp (optional) | ✓ site plugins | partial (resolver plugins) | ✓ 1,000+ sites |
| HLS / DASH | ✓ | ✓ | – | – |
| Click'n'Load | ✓ (local only) | ✓ | – | – |
| Clipboard watch | ✓ | ✓ | – | – |
| Chunked / resumable downloads | ✓ / ✓ | ✓ / ✓ | – / ✓ | – |
| Speed limit | ✓ global | ✓ global and per download | ✓ profiles | – |
| Auto-extract with password list | ✓ ZIP, 7z, RAR | ✓ | – | – |
| Other protocols | ✗ (HTTP(S), HLS, DASH) | ✓ FTP, Usenet | ✓ FTP, BitTorrent, magnet | – |
| Premium / debrid accounts | partial: YouTube login; no debrid | **✓** | – | – |
| Captcha solving | ✗ | **✓** | – | – |
| Packagizer / rules | ✗ | **✓** | – | – |
| Scheduler | ✗ | **✓** | – | – |
| Router reconnect | ✗ | **✓** | – | – |
| Remote control | ✗ | **✓** MyJDownloader | ✓ CLI, headless server | – |
| Plugins / host support | partial: extension points in code, no add-ons | **✓** ~1,100 host plugins | ✓ plugin marketplace | – |
| Languages | English, German | **many** | English, Chinese | multiple |
| Platforms | macOS 11+, Apple Silicon only | **Windows, macOS, Linux, NAS** | macOS 13+, Windows, Linux | macOS 13+ |
| License | MIT, open source | GPLv3, open source | MIT, open source | paid |
| Telemetry / ads | none | official site lists "optional software offers-free" installers | – | – |

✓ supported · partial = limited · ✗ not supported · planned = being built · – = not stated on the
official site. **Bold** marks where JDownloader 2 is clearly ahead. Sources, checked 2026-12-05:
[jdownloader.org](https://jdownloader.org/jdownloader2) and its
[knowledge base](https://support.jdownloader.org/en/knowledgebase), the
[Motrix README](https://github.com/agalwood/Motrix), and the
[Downie page](https://software.charliemonroe.net/downie/). The plugin counts come from the
JDownloader 2 source tree (2024 mirror).

**Which one?** Pick JDownloader 2 if you use premium or debrid accounts, need captcha handling, rules
or remote control, or work on Windows or Linux. Pick Motrix for BitTorrent, and Downie if you only
want videos from many sites in a polished paid app. Pick RuDownloader if you want a light, native,
open-source Mac app for direct links, streams and archives that starts in a blink.

## Roadmap

- Later: debrid accounts, more native site extractors, a browser extension, link containers (DLC/RSDF/CCF), a
  scheduler and rules, a tray icon, self-update, Windows and Linux.

## License

RuDownloader is released under the [MIT License](LICENSE).

### Third-party notices

- **unRAR:** RAR extraction uses the unRAR source by Alexander Roshal, built in through the
  `unrar` crate. Its licence allows extracting RAR archives; the code may not be used to re-create
  the RAR compression algorithm. The licence text ships in the app bundle
  (`Contents/Resources/licenses/UnRAR-LICENSE.txt`).
- **Inter:** the UI font is Inter, under the SIL Open Font License 1.1
  ([crates/rd-app/assets/fonts/Inter-LICENSE](crates/rd-app/assets/fonts/Inter-LICENSE)).
- All other Rust dependencies are under MIT, Apache-2.0 or similar permissive licences; see
  `Cargo.lock` for the full list.

## Screenshots, regenerated

The screenshots above are rendered from the real app with fake data, headlessly, so nothing reaches
the network or your own data:

```sh
./scripts/screenshots.sh
```

This builds the standalone tool in `tools/screenshots/` (not part of the workspace) and writes the
PNGs to `docs/screenshots/`. See the script header for how the fake data and the fake "running"
downloads work.
