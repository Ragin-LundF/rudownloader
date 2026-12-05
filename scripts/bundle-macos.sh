#!/usr/bin/env bash
# Builds an Apple Silicon (arm64 only) RuDownloader.app and .dmg under target/bundle.
# No x86_64 slice: Intel code needs Rosetta, which macOS 28 no longer has.
# Signing: ad-hoc only (codesign -s -). No Developer ID signing or notarisation, so
# Gatekeeper blocks the first launch: System Settings > Privacy & Security > Open Anyway.
set -euo pipefail

cd "$(dirname "$0")/.."
APP_NAME=RuDownloader
BUNDLE_ID=org.rudownloader.app # confirmed for the MVP (Q-315)
TARGET=aarch64-apple-darwin
OUT=target/bundle
APP="$OUT/$APP_NAME.app"
export MACOSX_DEPLOYMENT_TARGET=11.0

VERSION=$(cargo pkgid -p rd-app | sed 's/.*[#@]//')
UNRAR_VERSION=$(cargo pkgid -p unrar_sys | sed 's/.*[#@]//')

rustup target add "$TARGET"
cargo build --release --locked -p rd-app --target "$TARGET"

rm -rf "$APP" "$OUT/$APP_NAME.dmg"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/licenses"
cp "target/$TARGET/release/rd-app" "$APP/Contents/MacOS/$APP_NAME"
# Fails the build if anything but arm64 ends up in the app.
[ "$(lipo -archs "$APP/Contents/MacOS/$APP_NAME")" = arm64 ]

licenses="$APP/Contents/Resources/licenses"
unrar_license=$(ls "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/"unrar_sys-$UNRAR_VERSION"/vendor/unrar/license.txt | head -n 1)
cp LICENSE "$licenses/LICENSE"
cp "$unrar_license" "$licenses/UnRAR-LICENSE.txt"
cp crates/rd-app/assets/fonts/Inter-LICENSE "$licenses/Inter-OFL.txt"
# shortcut: hand-written notice, no cargo-about; generate THIRD-PARTY from Cargo.lock when a tool is adopted.
cat > "$licenses/README" <<TXT
$APP_NAME $VERSION is licensed under the MIT licence (LICENSE).

Bundled third-party texts:
- UnRAR-LICENSE.txt: unRAR source by Alexander Roshal, built in via the unrar_sys crate $UNRAR_VERSION.
  The unRAR code may not be used to re-create the RAR compression algorithm.
- Inter-OFL.txt: Inter font (SIL Open Font License 1.1), embedded in the UI.

Other Rust crates are under MIT/Apache-2.0-style licences; see Cargo.lock in the source repository.
TXT

icon_png=crates/rd-app/assets/icon.png
iconset="$OUT/AppIcon.iconset"
rm -rf "$iconset" && mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$icon_png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$icon_png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$iconset"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$APP_NAME</string>
  <key>CFBundleDisplayName</key><string>$APP_NAME</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleExecutable</key><string>$APP_NAME</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSArchitecturePriority</key><array><string>arm64</string></array>
  <key>LSRequiresNativeExecution</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$APP/Contents/Info.plist" >/dev/null

codesign --force -s - "$APP"
hdiutil create -quiet -volname "$APP_NAME" -srcfolder "$APP" -ov -format UDZO "$OUT/$APP_NAME.dmg"
echo "$APP"
echo "$OUT/$APP_NAME.dmg"
