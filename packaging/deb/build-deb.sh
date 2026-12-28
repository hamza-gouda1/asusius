#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
# Build a pure-Rust .deb package from target/release binaries (building if needed).
set -euo pipefail
umask 022

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
PREBUILT=0
OFFLINE=0
OUT_DIR=""
for arg in "$@"; do
    case "$arg" in
        --prebuilt) PREBUILT=1 ;;
        --offline) OFFLINE=1 ;;
        -*) echo "Unknown option: $arg" >&2; exit 2 ;;
        *) OUT_DIR=$arg ;;
    esac
done
OUT_DIR=${OUT_DIR:-$ROOT/dist}
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT

VER=$(awk -F': ' '/^Version:/ {print $2; exit}' "$ROOT/packaging/deb/control")
ARCH=$(awk -F': ' '/^Architecture:/ {print $2; exit}' "$ROOT/packaging/deb/control")
PKG_DIR="$STAGE/asusius_${VER}_${ARCH}"

if [ "$PREBUILT" = 0 ]; then
    if [ "$OFFLINE" = 1 ]; then
        CARGO_INCREMENTAL=0 cargo build --manifest-path "$ROOT/Cargo.toml" --release --workspace --locked --offline
    else
        CARGO_INCREMENTAL=0 cargo build --manifest-path "$ROOT/Cargo.toml" --release --workspace --locked --offline \
            || CARGO_INCREMENTAL=0 cargo build --manifest-path "$ROOT/Cargo.toml" --release --workspace --locked
    fi
fi

for b in asusius asusius-gui asusiusd asusius-helper; do
    if [ ! -x "$ROOT/target/release/$b" ]; then
        echo "Missing release binary: $ROOT/target/release/$b" >&2
        exit 1
    fi
done

ver_out=$("$ROOT/target/release/asusius" --version 2>&1 || true)
if [[ "$ver_out" != *"$VER"* ]]; then
    echo "Release binary version mismatch: expected $VER, got '$ver_out'" >&2
    exit 1
fi
gui_help=$("$ROOT/target/release/asusius-gui" --help 2>&1 || true)
if [[ "$gui_help" == *"--qa-audit"* ]]; then
    echo "Refusing QA-instrumented binary for .deb packaging; rebuild without --features qa" >&2
    exit 1
fi

mkdir -p \
    "$PKG_DIR/DEBIAN" \
    "$PKG_DIR/usr/bin" \
    "$PKG_DIR/usr/libexec" \
    "$PKG_DIR/usr/lib/systemd/user" \
    "$PKG_DIR/usr/share/applications" \
    "$PKG_DIR/usr/share/metainfo" \
    "$PKG_DIR/usr/share/polkit-1/actions" \
    "$PKG_DIR/usr/share/icons/hicolor/scalable/apps" \
    "$PKG_DIR/usr/share/asusius/quirks" \
    "$PKG_DIR/usr/share/gnome-shell/extensions/asusius-quick@hamza-gouda"

cp "$ROOT/packaging/deb/control" "$PKG_DIR/DEBIAN/control"
chmod 0755 "$PKG_DIR" "$PKG_DIR/DEBIAN"
chmod 0644 "$PKG_DIR/DEBIAN/control"
install -Dm0755 "$ROOT/packaging/deb/postinst" "$PKG_DIR/DEBIAN/postinst"

install -Dm0755 "$ROOT/target/release/asusius" "$PKG_DIR/usr/bin/asusius"
install -Dm0755 "$ROOT/target/release/asusius-gui" "$PKG_DIR/usr/bin/asusius-gui"
install -Dm0755 "$ROOT/target/release/asusiusd" "$PKG_DIR/usr/bin/asusiusd"
install -Dm0755 "$ROOT/target/release/asusius-helper" "$PKG_DIR/usr/libexec/asusius-helper"
ln -s asusius "$PKG_DIR/usr/bin/asusius-mcp"

install -Dm0644 "$ROOT/packaging/polkit/io.github.hamzagouda.asusius.policy" \
    "$PKG_DIR/usr/share/polkit-1/actions/io.github.hamzagouda.asusius.policy"
install -Dm0644 "$ROOT/data/Asusius.desktop" \
    "$PKG_DIR/usr/share/applications/io.github.hamzagouda.Asusius.desktop"
install -Dm0644 "$ROOT/data/Asusius.metainfo.xml" \
    "$PKG_DIR/usr/share/metainfo/io.github.hamzagouda.Asusius.metainfo.xml"
install -Dm0644 "$ROOT/data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg" \
    "$PKG_DIR/usr/share/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg"
install -Dm0644 "$ROOT/data/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg" \
    "$PKG_DIR/usr/share/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg"
for ico in "$ROOT"/data/icons/hicolor/scalable/actions/asusius-*-symbolic.svg; do
    install -Dm0644 "$ico" "$PKG_DIR/usr/share/icons/hicolor/scalable/actions/$(basename "$ico")"
done
install -Dm0644 "$ROOT/data/systemd/asusiusd.service" \
    "$PKG_DIR/usr/lib/systemd/user/asusiusd.service"
install -Dm0644 "$ROOT/data/quirks/models.json" \
    "$PKG_DIR/usr/share/asusius/quirks/models.json"
install -Dm0644 "$ROOT/packaging/udev/99-asusius.rules" \
    "$PKG_DIR/usr/lib/udev/rules.d/99-asusius.rules"
install -Dm0644 "$ROOT/packaging/sysusers/asusius.conf" \
    "$PKG_DIR/usr/lib/sysusers.d/asusius.conf"
install -Dm0644 "$ROOT/LICENSE" \
    "$PKG_DIR/usr/share/doc/asusius/copyright"

cp -r "$ROOT/extension/asusius-quick@hamza-gouda/." \
    "$PKG_DIR/usr/share/gnome-shell/extensions/asusius-quick@hamza-gouda/"
rm -f "$PKG_DIR/usr/share/gnome-shell/extensions/asusius-quick@hamza-gouda/schemas/gschemas.compiled"
if command -v glib-compile-schemas >/dev/null 2>&1; then
    glib-compile-schemas "$PKG_DIR/usr/share/gnome-shell/extensions/asusius-quick@hamza-gouda/schemas"
fi

mkdir -p "$OUT_DIR"
find "$PKG_DIR" -type d -exec chmod 0755 {} +
dpkg-deb --build --root-owner-group "$PKG_DIR" "$OUT_DIR/asusius_${VER}_${ARCH}.deb"
