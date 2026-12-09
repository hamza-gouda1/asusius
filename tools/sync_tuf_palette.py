#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Generate the shared TUF palette from Bordeaux tokens, without GTK or installation.

    python3 tools/sync_tuf_palette.py --source ../bordeaux-gnome --target . [--check]

Both repository paths are explicit. Only generated palette files in target are written.
"""
from __future__ import annotations

import argparse
import re
import sys
import tomllib
from pathlib import Path

BEGIN = "/* BEGIN GENERATED BORDEAUX PALETTE */"
END = "/* END GENERATED BORDEAUX PALETTE */"
RUST_BEGIN = "// BEGIN GENERATED BORDEAUX PALETTE"
RUST_END = "// END GENERATED BORDEAUX PALETTE"
ROLE_TOKENS = {
    "accent_bg_color": "accent", "accent_fg_color": "on-accent",
    "accent_color": "accent-text", "gold_color": "gold",
    "window_bg_color": "bg-1", "window_fg_color": "fg-0",
    "view_bg_color": "bg-2", "view_fg_color": "fg-0",
    "headerbar_bg_color": "bg-1", "headerbar_fg_color": "fg-0",
    "headerbar_backdrop_color": "bg-1", "sidebar_bg_color": "sidebar",
    "sidebar_fg_color": "fg-1", "sidebar_backdrop_color": "sidebar",
    "card_bg_color": "bg-2", "card_fg_color": "fg-0",
    "popover_bg_color": "bg-3", "popover_fg_color": "fg-0",
    "dialog_bg_color": "bg-2", "dialog_fg_color": "fg-0",
    "thumbnail_bg_color": "bg-3",
}
TOKENS = sorted(set(ROLE_TOKENS.values()) | {"fg-1"})


def source_palettes(source: Path) -> tuple[dict, dict]:
    data = tomllib.loads((source / "tokens/tokens.toml").read_text())
    palettes = {}
    for scheme, variant in (("dark", "Bordeaux"), ("light", "Merlot-Day")):
        p = data["variant"][variant]["palette"]
        palettes[scheme] = {key: p[key].upper() for key in TOKENS}
    accents = {name.lower(): item["palette"]["accent"].upper()
               for name, item in data["variant"].items()}
    for value in [v for p in palettes.values() for v in p.values()] + list(accents.values()):
        if not re.fullmatch(r"#[0-9A-F]{6}", value):
            raise ValueError(f"shared palette requires opaque hex colours: {value!r}")
    return palettes, accents


def _rust_hex_struct(name: str, palette: dict) -> list[str]:
    fields = (
        ("accent", "accent"),
        ("accent_text", "accent-text"),
        ("bg_1", "bg-1"),
        ("bg_2", "bg-2"),
        ("bg_3", "bg-3"),
        ("fg_0", "fg-0"),
        ("fg_1", "fg-1"),
        ("gold", "gold"),
        ("on_accent", "on-accent"),
        ("sidebar", "sidebar"),
    )
    lines = [f"pub const {name}: PaletteHex = PaletteHex {{"]
    lines.extend(f'    {field}: "{palette[token]}",' for field, token in fields)
    lines.append("};")
    return lines


def rust_palette_block(original: str, palettes: dict, accents: dict) -> str:
    if RUST_BEGIN not in original:
        raise ValueError(f"target palette.rs missing {RUST_BEGIN}")
    start = original.index(RUST_BEGIN)
    if RUST_END not in original[start:]:
        raise ValueError("target palette.rs has BEGIN marker without matching END marker")
    stop = original.index(RUST_END, start) + len(RUST_END)
    lines = [RUST_BEGIN]
    lines.extend(_rust_hex_struct("DARK_HEX", palettes["dark"]))
    lines.append("")
    lines.extend(_rust_hex_struct("LIGHT_HEX", palettes["light"]))
    lines.append("")
    for rust_name, key in (
        ("ACCENT_BORDEAUX", "bordeaux"),
        ("ACCENT_OXBLOOD_NOIR", "oxblood-noir"),
        ("ACCENT_MERLOT_DAY", "merlot-day"),
    ):
        if key not in accents:
            raise ValueError(f"missing Bordeaux variant accent: {key}")
        lines.append(f'pub const {rust_name}: &str = "{accents[key]}";')
    lines.append(RUST_END)
    return original[:start] + "\n".join(lines) + original[stop:]


def css_palette(original: str, palette: dict, scheme: str) -> str:
    lines = [BEGIN]
    lines += [f"@define-color {role} {palette[token]};" for role, token in ROLE_TOKENS.items()]
    alpha = "0.06" if scheme == "dark" else "0.07"
    lines += ["@define-color banner_bg_color alpha(@accent_bg_color, 0.12);",
              f"@define-color tile_border alpha({palette['fg-0']}, {alpha});", END]
    block = "\n".join(lines)
    if BEGIN in original:
        start = original.index(BEGIN)
        if END not in original[start:]:
            raise ValueError("target stylesheet has BEGIN marker without matching END marker")
        stop = original.index(END, start) + len(END)
    else:
        definitions = list(re.finditer(r"^@define-color .+;$", original, re.M))
        if not definitions:
            raise ValueError("target stylesheet has no palette block")
        start, stop = definitions[0].start(), definitions[-1].end()
    return original[:start] + block + original[stop:]


def has_tuf_hardware() -> bool:
    """Return True if ASUS TUF keyboard backlight or platform WMI sysfs nodes exist."""
    return (
        Path("/sys/class/leds/asus::kbd_backlight").exists()
        or Path("/sys/devices/platform/asus-nb-wmi").exists()
    )


def generated_files(source: Path, target: Path) -> dict[Path, str]:
    tokens_path = source / "tokens/tokens.toml"
    if not tokens_path.is_file():
        raise FileNotFoundError(f"missing Bordeaux tokens file: {tokens_path}")
    gui = target / "crates/asusius-gui"
    palette_rs = gui / "src/palette.rs"
    resources = gui / "resources"
    if not target.is_dir() or not resources.is_dir() or not palette_rs.is_file():
        raise FileNotFoundError(f"Asusius Rust GUI palette targets not found under {gui}")
    palettes, accents = source_palettes(source)
    outputs = {
        palette_rs: rust_palette_block(
            palette_rs.read_text(encoding="utf-8"), palettes, accents
        )
    }
    for scheme, filename in (("light", "style.css"), ("dark", "style-dark.css")):
        path = resources / filename
        if not path.is_file():
            raise FileNotFoundError(f"missing target stylesheet: {path}")
        outputs[path] = css_palette(path.read_text(encoding="utf-8"), palettes[scheme], scheme)
    return outputs


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--source", default=Path(__file__).resolve().parent.parent, type=Path,
                    help="Bordeaux repository (default: current repository)")
    ap.add_argument("--target", required=True, type=Path, help="Asusius repository")
    ap.add_argument("--check", action="store_true", help="report stale files without writing")
    ap.add_argument("--require-device", action="store_true",
                    help="fail cleanly if ASUS TUF keyboard/WMI hardware is not present")
    args = ap.parse_args(argv)
    if args.require_device and not has_tuf_hardware():
        print("error: ASUS TUF keyboard/WMI hardware not detected", file=sys.stderr)
        return 1
    stale = []
    try:
        files = generated_files(args.source, args.target)
        for path, text in files.items():
            if path.exists() and path.read_text(encoding="utf-8") == text:
                continue
            stale.append(path)
            if args.check:
                print(f"stale shared palette: {path}")
            else:
                path.write_text(text, encoding="utf-8")
    except (OSError, ValueError, tomllib.TOMLDecodeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    return 1 if args.check and stale else 0


if __name__ == "__main__":
    raise SystemExit(main())
