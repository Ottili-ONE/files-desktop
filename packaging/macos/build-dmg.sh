#!/bin/bash
# Builds "Ottili Files.app" and a .dmg from the release binary. Runs on macOS only.
# Usage: packaging/macos/build-dmg.sh <version> <output-dir>
set -euo pipefail
VERSION="${1:?version}"; OUT="${2:?output dir}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
APP="$OUT/Ottili Files.app"
rm -rf "$APP" "$OUT/icon.iconset"; mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$OUT/icon.iconset"

cp "$ROOT/target/release/ottili-files-app" "$APP/Contents/MacOS/ottili-files-app"
cp "$ROOT/target/release/ottili-files" "$APP/Contents/MacOS/ottili-files"

# The Dock picture is the 1024 px macOS version of the logo.
SRC="$ROOT/crates/gui/assets/macos-dock-1024.png"
for s in 16 32 128 256 512; do
  sips -z $s $s "$SRC" --out "$OUT/icon.iconset/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) "$SRC" --out "$OUT/icon.iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$OUT/icon.iconset" -o "$APP/Contents/Resources/OttiliFiles.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Ottili Files</string>
  <key>CFBundleDisplayName</key><string>Ottili Files</string>
  <key>CFBundleIdentifier</key><string>one.ottili.files</string>
  <key>CFBundleExecutable</key><string>ottili-files-app</string>
  <key>CFBundleIconFile</key><string>OttiliFiles</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>GPL-3.0-only</string>
</dict></plist>
PLIST

# Not a paid Developer ID signature: an ad-hoc one, so the app starts on Apple silicon after the Gatekeeper prompt.
codesign --force --sign - "$APP/Contents/MacOS/ottili-files"
# The Finder marks. Not verified on a Mac yet: if they do not build, the app is packaged without them (it then
# offers no switch for them) and the log says so.
if ! "$ROOT/packaging/macos/build-finder.sh" "$VERSION" "$APP"; then
  echo "WARNING: the Finder extension did not build; the app is packaged without it" >&2
  rm -rf "$APP/Contents/PlugIns"
fi
# The extension is signed with its own rights above, so no --deep here: that would take them away again.
codesign --force --sign - "$APP"

STAGE="$OUT/dmg-root"; rm -rf "$STAGE"; mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"; ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "Ottili Files" -srcfolder "$STAGE" -ov -format UDZO "$OUT/OttiliFiles-$VERSION-macos-$(uname -m).dmg"
rm -rf "$OUT/icon.iconset" "$STAGE"
