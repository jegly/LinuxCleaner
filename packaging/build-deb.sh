#!/bin/sh
# Builds dist/linuxcleaner_<version>_<arch>.deb
set -eu

cd "$(dirname "$0")/.."
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
ARCH=$(dpkg --print-architecture)
ID=io.github.jegly.LinuxCleaner
PKG=dist/pkg

cargo test --release --workspace
cargo build --release --workspace

rm -rf "$PKG"
install -Dm755 target/release/linuxcleaner "$PKG/usr/bin/linuxcleaner"
install -Dm755 target/release/linuxcleaner-helper "$PKG/usr/libexec/linuxcleaner/linuxcleaner-helper"
install -Dm644 "data/$ID.policy" "$PKG/usr/share/polkit-1/actions/$ID.policy"
install -Dm644 "data/$ID.desktop" "$PKG/usr/share/applications/$ID.desktop"
install -Dm644 "data/$ID.metainfo.xml" "$PKG/usr/share/metainfo/$ID.metainfo.xml"
install -Dm644 "data/icons/$ID.svg" "$PKG/usr/share/icons/hicolor/scalable/apps/$ID.svg"
install -Dm644 LICENSE "$PKG/usr/share/doc/linuxcleaner/copyright"

mkdir -p "$PKG/DEBIAN"
cat > "$PKG/DEBIAN/control" <<EOF
Package: linuxcleaner
Version: $VERSION
Architecture: $ARCH
Maintainer: jegly
Section: utils
Priority: optional
Depends: libgtk-4-1 (>= 4.14), libadwaita-1-0 (>= 1.6), pkexec | policykit-1
Homepage: https://github.com/jegly/LinuxCleaner
Description: Delete logs, caches and privacy traces
 GTK4 app that deletes system logs, the systemd journal, crash reports,
 package caches, browser data, thumbnails, shell history and app caches.
 No network access. Root work goes through a pkexec helper.
EOF

mkdir -p dist
OUT="dist/linuxcleaner_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$PKG" "$OUT"
echo "$OUT"
