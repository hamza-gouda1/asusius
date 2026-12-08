# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Model quirks table loader matching DMI vendor/board strings with Rust parity."""
from __future__ import annotations

import json
import os
from dataclasses import dataclass
from pathlib import Path

_DEFAULT_QUIRKS = {
    "version": 1,
    "profiles": [
        {
            "id": "generic-linux",
            "family": "Generic Linux System",
            "vendor_patterns": ["*"],
            "board_patterns": ["*"],
            "cpu_platform": "unknown",
            "firmware_driver": "generic",
            "rgb_topology": "none",
            "tuf_single_color_breathe": False,
            "supports_fan_curves": False,
            "supports_mux": False,
            "ppt_known_missing_kernel_table": False,
            "notes": "",
        }
    ],
}


@dataclass
class DmiInfo:
    sys_vendor: str = ""
    product_name: str = ""
    product_family: str = ""
    board_name: str = ""
    bios_version: str = ""


def _read_dmi_field(root: Path, key: str) -> str:
    try:
        return (
            (root / "sys/class/dmi/id" / key)
            .read_text(encoding="utf-8", errors="replace")
            .strip()
        )
    except OSError:
        return ""


def read_dmi(root: Path = Path("/")) -> DmiInfo:
    return DmiInfo(
        sys_vendor=_read_dmi_field(root, "sys_vendor"),
        product_name=_read_dmi_field(root, "product_name"),
        product_family=_read_dmi_field(root, "product_family"),
        board_name=_read_dmi_field(root, "board_name"),
        bios_version=_read_dmi_field(root, "bios_version"),
    )


def wildcard_match_score(pattern: str, candidate: str) -> int | None:
    p = pattern.strip().lower()
    c = candidate.strip().lower()
    if p == "*":
        return 1
    if not c:
        return None
    if p.endswith("*"):
        prefix = p[:-1]
        if c.startswith(prefix):
            return len(prefix) + 2
        return None
    if p == c:
        return len(p) + 100
    return None


def _max_pattern_score(patterns: list[str], candidates: list[str]) -> int:
    best = 0
    for pat in patterns:
        for cand in candidates:
            s = wildcard_match_score(pat, cand)
            if s is not None and s > best:
                best = s
    return best


def find_quirks_json() -> Path | None:
    candidates = [
        Path(__file__).resolve().parents[3] / "data/quirks/models.json",
        Path(__file__).with_name("quirks_models.json"),
        Path("/usr/share/asusius/quirks/models.json"),
        Path("/usr/local/share/asusius/quirks/models.json"),
    ]
    for p in candidates:
        if p.is_file():
            return p
    return None


def load_quirks_table(path: Path | None = None) -> list[dict]:
    p = path or find_quirks_json()
    if p is not None:
        try:
            data = json.loads(p.read_text(encoding="utf-8"))
            if (
                data.get("version") == 1
                and isinstance(data.get("profiles"), list)
                and data["profiles"]
            ):
                return data["profiles"]
        except (OSError, ValueError):
            pass
    return _DEFAULT_QUIRKS["profiles"]


def match_dmi(dmi: DmiInfo, profiles: list[dict] | None = None) -> dict:
    profs = profiles if profiles is not None else load_quirks_table()
    cands = [dmi.board_name.strip(), dmi.product_name.strip(), dmi.product_family.strip()]
    best: tuple[int, dict] | None = None
    for prof in profs:
        v_score = _max_pattern_score(prof.get("vendor_patterns") or [], [dmi.sys_vendor.strip()])
        b_score = _max_pattern_score(prof.get("board_patterns") or [], cands)
        if v_score == 0 or b_score == 0:
            continue
        tot = v_score * 100 + b_score
        if best is None or tot > best[0]:
            best = (tot, prof)
    return best[1] if best is not None else profs[-1]


def quirks_override_path() -> Path:
    base = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
    return base / "asusius/quirks-override.json"


def reset_quirks_override(*, dry_run: bool = False) -> dict:
    p = quirks_override_path()
    existed = p.exists()
    if existed and not dry_run:
        p.unlink(missing_ok=True)
    return {"ok": True, "dry_run": dry_run, "removed": existed, "path": str(p)}
