# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Package changelog fetching, ANSI scrubbing, and CVE/USN/GHSA advisory extraction."""
from __future__ import annotations

import re
import subprocess
import time

MAX_CHANGELOG_BYTES = 32 * 1024
_PKG_NAME_RE = re.compile(r"^[a-z0-9][a-z0-9+.:-]{0,127}$")
_ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-_]")
_CVE_RE = re.compile(r"\bCVE-\d{4}-\d{4,7}\b")
_USN_RE = re.compile(r"\bUSN-\d{3,6}-\d{1,3}\b")
_GHSA_RE = re.compile(
    r"\bGHSA-[23456789cfghjmpqrvwx]{4}-[23456789cfghjmpqrvwx]{4}-[23456789cfghjmpqrvwx]{4}\b"
)


def is_valid_package_name(name: str) -> bool:
    return bool(_PKG_NAME_RE.match(name or ""))


def strip_ansi_and_controls(text: str, max_bytes: int = MAX_CHANGELOG_BYTES) -> str:
    clean = _ANSI_RE.sub("", text or "")
    out_chars: list[str] = []
    byte_len = 0
    for ch in clean:
        cp = ord(ch)
        if ch in ("\n", "\t") or (
            cp >= 0x20 and cp != 0x7F and not (0x200B <= cp <= 0x200F)
            and not (0x202A <= cp <= 0x202E)
        ):
            b = len(ch.encode("utf-8"))
            if byte_len + b > max_bytes:
                break
            out_chars.append(ch)
            byte_len += b
    return "".join(out_chars)


def extract_security_advisories(text: str) -> list[dict]:
    seen: set[str] = set()
    out: list[dict] = []
    for pattern, kind, base in (
        (_CVE_RE, "cve", "https://nvd.nist.gov/vuln/detail/"),
        (_USN_RE, "usn", "https://ubuntu.com/security/notices/"),
        (_GHSA_RE, "ghsa", "https://github.com/advisories/"),
    ):
        for m in pattern.finditer(text):
            aid = m.group(0)
            if aid not in seen:
                seen.add(aid)
                out.append({"kind": kind, "id": aid, "url": base + aid})
    return out


def summarize_changelog_lines(clean_text: str, max_lines: int = 40) -> str:
    kept: list[str] = []
    for line in clean_text.splitlines():
        t = line.rstrip()
        if not t and (not kept or kept[-1] == ""):
            continue
        kept.append(t)
        if len(kept) >= max_lines:
            break
    return "\n".join(kept)


def build_changelog_entry(
    package: str,
    source: str,
    from_version: str | None,
    to_version: str | None,
    raw_text: str,
    fetched_ts: float | None = None,
) -> dict:
    clean = strip_ansi_and_controls(raw_text, MAX_CHANGELOG_BYTES)
    return {
        "package": package,
        "source": source,
        "from_version": from_version,
        "to_version": to_version,
        "summary": summarize_changelog_lines(clean, 40),
        "advisories": extract_security_advisories(clean),
        "fetched_ts": int(time.time() if fetched_ts is None else fetched_ts),
    }


def fetch_apt_changelog(package: str, *, timeout_s: float = 8.0) -> dict:
    if not is_valid_package_name(package):
        raise ValueError(f"invalid package name: {package!r}")
    raw = ""
    try:
        r = subprocess.run(
            ["apt-get", "changelog", package],
            capture_output=True, text=True, timeout=timeout_s, stdin=subprocess.DEVNULL,
        )
        if r.returncode == 0 and r.stdout.strip():
            raw = r.stdout
    except (OSError, subprocess.SubprocessError):
        raw = ""
    if not raw:
        raw = f"No online changelog available for {package}."
    return build_changelog_entry(package, "apt", None, None, raw)
