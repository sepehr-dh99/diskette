#!/usr/bin/env bash
# Builds dist/Diskette.app and a zip of it from source. macOS only.
#
#   ./scripts/build-app.sh            # release build, ad-hoc signed
#   SIGN_ID="Developer ID Application: …" ./scripts/build-app.sh
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/env.sh

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
ARCH=$(uname -m)
APP=dist/Diskette.app

echo "==> toolchain"
rustc --version
cargo --version
xcode-select -p || echo "(no Xcode developer directory selected)"

echo "==> cargo build --release"
cargo build --release -p diskette-app -p diskette-cli

echo "==> bundling $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/diskette-app "$APP/Contents/MacOS/Diskette"
cp target/release/diskette "$APP/Contents/Resources/diskette"
sed "s/__VERSION__/$VERSION/g" packaging/Info.plist > "$APP/Contents/Info.plist"

ICONSET="$(mktemp -d)/Diskette.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z "$s" "$s" assets/icon-1024.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  d=$((s * 2))
  sips -z "$d" "$d" assets/icon-1024.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Diskette.icns"

echo "==> signing"
if [[ -n "${SIGN_ID:-}" ]]; then
  codesign --force --options runtime --timestamp --sign "$SIGN_ID" "$APP/Contents/Resources/diskette"
  codesign --force --options runtime --timestamp --sign "$SIGN_ID" "$APP"
else
  # Ad-hoc signature with a designated requirement on the bundle id only, so
  # macOS keeps the Full Disk Access grant across rebuilds (a plain ad-hoc
  # signature is tied to the exact binary and loses it on every build).
  REQ='=designated => identifier "io.github.sepehr-dh99.diskette"'
  codesign --force --options runtime --sign - "$APP/Contents/Resources/diskette"
  codesign --force --options runtime --sign - -r "$REQ" "$APP"
fi
codesign --verify --strict "$APP"

ZIP="dist/Diskette-${VERSION}-macos-${ARCH}.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"
echo "==> done"
du -sh "$APP" "$ZIP"
