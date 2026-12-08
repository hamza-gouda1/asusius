#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
# Build a .deb package from the current source tree and optional release Rust binaries.
set -euo pipefail
umask 022

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
OUT_DIR=${1:-$ROOT/dist}
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT

VER=$(awk -F': ' '/^Version:/ {print $2; exit}' "$ROOT/packaging/deb/control")
ARCH=$(awk -F': ' '/^Architecture:/ {print $2; exit}' "$ROOT/packaging/deb/control")
PKG_DIR="$STAGE/asusius_${VER}_${ARCH}"

mkdir -p \
    "$PKG_DIR/DEBIAN" \
    "$PKG_DIR/usr/bin" \
    "$PKG_DIR/usr/libexec" \
    "$PKG_DIR/usr/lib/asusius" \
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

python3 - "$ROOT/src/asusius" "$PKG_DIR/usr/lib/asusius/asusius" <<'PYTHON'
import shutil
import sys

shutil.copytree(
    sys.argv[1],
    sys.argv[2],
    ignore=shutil.ignore_patterns(".mimosa", "__pycache__", "*.pyc", "*.pyo"),
)
PYTHON

cat >"$PKG_DIR/usr/bin/asusius-gui" <<'SH'
#!/bin/sh
PYTHONPATH="/usr/lib/asusius${PYTHONPATH:+:$PYTHONPATH}" exec python3 -m asusius.ui "$@"
SH
chmod 0755 "$PKG_DIR/usr/bin/asusius-gui"

if [ -x "$ROOT/target/release/asusius" ]; then
    install -Dm0755 "$ROOT/target/release/asusius" "$PKG_DIR/usr/bin/asusius"
    cat >"$PKG_DIR/usr/bin/asusius-mcp" <<'SH'
#!/bin/sh
exec /usr/bin/asusius mcp "$@"
SH
    chmod 0755 "$PKG_DIR/usr/bin/asusius-mcp"
else
    cat >"$PKG_DIR/usr/bin/asusius" <<'SH'
#!/bin/sh
PYTHONPATH="/usr/lib/asusius${PYTHONPATH:+:$PYTHONPATH}" exec python3 -m asusius "$@"
SH
    cat >"$PKG_DIR/usr/bin/asusius-mcp" <<'SH'
#!/bin/sh
PYTHONPATH="/usr/lib/asusius${PYTHONPATH:+:$PYTHONPATH}" exec python3 -m asusius mcp "$@"
SH
    chmod 0755 "$PKG_DIR/usr/bin/asusius" "$PKG_DIR/usr/bin/asusius-mcp"
fi

if [ -x "$ROOT/target/release/asusiusd" ]; then
    install -Dm0755 "$ROOT/target/release/asusiusd" "$PKG_DIR/usr/bin/asusiusd"
else
    cat >"$PKG_DIR/usr/bin/asusiusd" <<'SH'
#!/bin/sh
PYTHONPATH="/usr/lib/asusius${PYTHONPATH:+:$PYTHONPATH}" exec python3 -m asusius.daemon "$@"
SH
    chmod 0755 "$PKG_DIR/usr/bin/asusiusd"
fi

if [ -x "$ROOT/target/release/asusius-helper" ]; then
    install -Dm0755 "$ROOT/target/release/asusius-helper" "$PKG_DIR/usr/libexec/asusius-helper"
else
    install -Dm0755 "$ROOT/src/asusius/helper.py" "$PKG_DIR/usr/libexec/asusius-helper"
fi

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
install -Dm0644 "$ROOT/data/systemd/asusiusd.service" \
    "$PKG_DIR/usr/lib/systemd/user/asusiusd.service"
install -Dm0644 "$ROOT/data/quirks/models.json" \
    "$PKG_DIR/usr/share/asusius/quirks/models.json"

cp -r "$ROOT/extension/asusius-quick@hamza-gouda/." \
    "$PKG_DIR/usr/share/gnome-shell/extensions/asusius-quick@hamza-gouda/"

mkdir -p "$OUT_DIR"
find "$PKG_DIR" -type d -exec chmod 0755 {} +
dpkg-deb --build --root-owner-group "$PKG_DIR" "$OUT_DIR/asusius_${VER}_${ARCH}.deb"
