#!/usr/bin/env bash
# Regenerates the README screenshots in docs/screenshots/.
#
# How: tools/screenshots renders the real RuDownloader window headlessly (egui_kittest + wgpu,
# 1280x800 points at 2x). Each shot starts the real core on a fresh temp data folder seeded with fake
# packages (example.com/example.org hosts, invented names) through the store API.
# "Running" downloads use a fake `demo` downloader registered as a plugin: it counts bytes up from
# the stored progress and never opens a connection. Click'n'Load is off, yt-dlp release checks point at
# a closed local port, archive passwords stay in memory (no keychain), and HOME is a temp folder.
# The Accounts shots store fake account names only (no cookies); their checks run a fake yt-dlp
# script against fake browser folders in that temp HOME.
#
# The tool is not a workspace member (own [workspace] in its Cargo.toml), so `cargo test --workspace`
# never builds it. Its build goes to target/screenshots, which `cargo clean` removes.
# Takes about a minute after the first build (the Downloads shots wait for the speed graph).
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$(pwd)
OUT="$ROOT/docs/screenshots"
WORK=$(mktemp -d "${TMPDIR:-/tmp}/rd-screenshots.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

cargo build --release --manifest-path tools/screenshots/Cargo.toml --target-dir target/screenshots
mkdir -p "$WORK/home"
HOME="$WORK/home" target/screenshots/release/rd-screenshots "$OUT" "$WORK"
ls -l "$OUT"/*.png
