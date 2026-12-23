#!/bin/bash
# Builds the Finder extension (marks and menu) into an app bundle. Runs on macOS only. It builds on the build
# server; the result has NOT been tried in a Finder. Usage: packaging/macos/build-finder.sh <version> <path to the .app>
set -euo pipefail
VERSION="${1:?version}"; APP="${2:?app bundle}"
SRC="$(cd "$(dirname "$0")/finder" && pwd)"
APPEX="$APP/Contents/PlugIns/OttiliFilesFinder.appex"
rm -rf "$APPEX"; mkdir -p "$APPEX/Contents/MacOS"
sed "s/@VERSION@/$VERSION/g" "$SRC/Info.plist" > "$APPEX/Contents/Info.plist"
swiftc -O -parse-as-library -application-extension -module-name OttiliFilesFinder \
  -target "$(uname -m)-apple-macos11.0" -framework Cocoa -framework FinderSync \
  -Xlinker -e -Xlinker _NSExtensionMain \
  "$SRC/FinderSync.swift" -o "$APPEX/Contents/MacOS/OttiliFilesFinder"
codesign --force --sign - --entitlements "$SRC/entitlements.plist" "$APPEX"
