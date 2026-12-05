# Changelog

All notable changes to RuDownloader are listed here.

## [1.0.0] - 2026-12-05

The first release. RuDownloader is a fast, native download manager for Macs with Apple Silicon.

### Adding links

- Paste links or a whole page of text, drop a `.txt` file, or accept a link suggested from your
  clipboard. RuDownloader checks every link before anything downloads.
- Finds the real files behind a link: direct downloads, video and audio on web pages, and streaming
  videos with a choice of quality. "Deep analyse" looks one step further for hidden links.
- Built-in support for MagentaMusik concert pages.
- YouTube and many other video sites, with the optional yt-dlp tool. The app can install it for you.
- Click'n'Load: web pages that offer it can send their links straight to the app. Nothing starts
  until you say so.

### Downloading

- Fast downloads over several connections per file.
- Downloads pick up where they left off after a pause, a crash or a restart.
- Failed downloads are retried automatically.
- One speed limit for all downloads, changed with one click, even while they run.
- Clean up finished downloads with one button (with Undo), or let the app do it for you. Your files
  always stay on disk.

### Archives

- ZIP, 7z and RAR archives are unpacked automatically when they finish, also when split into parts.
- Keep a list of archive passwords. RuDownloader tries them in order and stores them safely in the
  macOS keychain.

### YouTube accounts

- Download age-restricted, members-only or "confirm you are not a bot" videos with your own YouTube
  login, taken from Chrome, Brave, Edge, Firefox, Safari or a `cookies.txt` file.
- Add several accounts. They are tried in your order, and an account that stops working is marked
  and skipped. Your login never leaves your Mac.

### Look and feel

- English and German.
- Light and dark themes, or follow your system setting.
- Keyboard shortcuts for every main action. Press `?` to see them.
- Searchable settings, grouped by topic.

### Privacy and safety

- No telemetry, no tracking, no ads.
- Links found on web pages cannot reach your Mac or your home network unless you allow it.
- Archives cannot write files outside the folder you chose.
- Secure connections are always checked.

### Good to know

- Needs macOS 11 (Big Sur) or later on a Mac with Apple Silicon. There is no Intel version.
- The app is not yet signed with an Apple Developer ID. On first start, open it once, then click
  **Open Anyway** in **System Settings → Privacy & Security**.
- Optional: install ffmpeg to join streamed video and audio into one file, and deno for full YouTube
  support.

[1.0.0]: https://github.com/Ragin-LundF/rudownloader/releases/tag/v1.0.0
