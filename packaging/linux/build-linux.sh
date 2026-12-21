#!/bin/bash
# Builds the Linux artifacts of Ottili Files: a .deb and a plain tarball with the same tree.
# Usage: packaging/linux/build-linux.sh <version> <output-dir>
# Needs: the release binaries (cargo build --release -p ottili-files-gui -p ottili-files-cli) and dpkg-deb.
set -euo pipefail
VERSION="${1:?version}"; OUT="${2:?output dir}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
mkdir -p "$OUT"

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64) DEBARCH=amd64 ;;
  aarch64) DEBARCH=arm64 ;;
  *) DEBARCH="$ARCH" ;;
esac

# The binaries link against libc/libgcc/libm only; the graphics stack is loaded at run time
# (software renderer, x11rb, fontconfig through dlopen), so those stay recommendations, not hard needs.
stage="$OUT/stage"
rm -rf "$stage"; mkdir -p "$stage/DEBIAN" "$stage/usr/bin" "$stage/usr/share/applications" "$stage/usr/share/doc/ottili-files"
cp "$ROOT/target/release/ottili-files-app" "$ROOT/target/release/ottili-files" "$stage/usr/bin/"
cp "$ROOT/packaging/linux/ottili-files.desktop" "$stage/usr/share/applications/"
for s in 16 24 32 48 64 128 256 512; do
  mkdir -p "$stage/usr/share/icons/hicolor/${s}x${s}/apps"
  cp "$ROOT/crates/gui/assets/mark-$s.png" "$stage/usr/share/icons/hicolor/${s}x${s}/apps/ottili-files.png"
done
cp "$ROOT/LICENSE" "$stage/usr/share/doc/ottili-files/copyright"
cat > "$stage/usr/share/doc/ottili-files/changelog" <<EOF
ottili-files ($VERSION) stable; urgency=medium

  * Ottili Files desktop app $VERSION.

 -- Ottili <release@ottili.one>  $(date -R)
EOF

cat > "$stage/DEBIAN/control" <<EOF
Package: ottili-files
Version: $VERSION
Architecture: $DEBARCH
Maintainer: Ottili <release@ottili.one>
Depends: libc6, libgcc-s1
Recommends: libfontconfig1
Section: net
Priority: optional
Homepage: https://files.ottili.one
Description: Desktop app for Ottili Files (files.ottili.one)
 Keeps a folder on this computer in sync with your Ottili Files spaces and
 backs up folders such as Documents, Desktop and Pictures into your private
 space. Includes the command line tool ottili-files.
License: GPL-3.0-only
EOF
dpkg-deb --build --root-owner-group "$stage" "$OUT/ottili-files_${VERSION}_${DEBARCH}.deb"

# The same tree as a plain tarball, for people who install without a package manager:
#   sudo tar -xzf ottili-files-linux-<arch>.tar.gz -C /
tar_root="$OUT/tar-root"; rm -rf "$tar_root"; mkdir -p "$tar_root"
cp -R "$stage/usr" "$tar_root/"
TARBALL="ottili-files-linux-$ARCH.tar.gz"
tar -czf "$OUT/$TARBALL" -C "$tar_root" usr
rm -rf "$stage" "$tar_root"
echo "built: $OUT/ottili-files_${VERSION}_${DEBARCH}.deb"
echo "built: $OUT/$TARBALL"