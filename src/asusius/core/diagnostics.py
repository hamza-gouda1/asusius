# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Sanitized, read-only system diagnostic collection for bug and hardware reports."""
from __future__ import annotations

import os
import platform
import re
import shutil
import subprocess
from pathlib import Path

from .. import __version__

_CTRL_RE = re.compile(r"[\x00-\x1f\x7f]")
_HOME_SEG_RE = re.compile(r"(/home/)([^/\s'\"]+)")
_DMI_DIR = Path("/sys/class/dmi/id")
_EXT_UUID = "asusius-quick@hamza-gouda"


def redact_text(text: object, *, max_len: int = 400) -> str:
    """Redact local home paths, usernames, and control characters from diagnostic text."""
    if text is None:
        return ""
    s = str(text)
    home = os.environ.get("HOME") or os.path.expanduser("~")
    if home and home not in ("/", "~"):
        s = s.replace(home, "~")
    s = _HOME_SEG_RE.sub(r"\1<user>", s)
    user = os.environ.get("USER") or os.environ.get("LOGNAME") or ""
    if len(user) >= 3 and user not in ("root", "user", "asus", "linux"):
        s = re.sub(rf"(?<![A-Za-z0-9_]){re.escape(user)}(?![A-Za-z0-9_])", "<user>", s)
    s = _CTRL_RE.sub(" ", s)
    s = " ".join(s.split())
    if len(s) > max_len:
        s = s[: max_len - 1].rstrip() + "…"
    return s


def _read_first(path: Path, max_len: int = 120) -> str | None:
    try:
        raw = path.read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        return None
    return redact_text(raw, max_len=max_len) if raw else None


def _os_pretty() -> str:
    try:
        content = Path("/etc/os-release").read_text(encoding="utf-8", errors="replace")
        for line in content.splitlines():
            if line.startswith("PRETTY_NAME="):
                val = line.split("=", 1)[1].strip().strip('"').strip("'")
                return redact_text(val, max_len=120)
    except OSError:
        pass
    return f"{platform.system()} {platform.release()}"


def _cmd_version(cmd: list[str]) -> str | None:
    exe = shutil.which(cmd[0])
    if not exe:
        return None
    try:
        res = subprocess.run([exe, *cmd[1:]], capture_output=True, text=True,
                             timeout=2.0, stdin=subprocess.DEVNULL)
    except (OSError, subprocess.SubprocessError):
        return None
    if res.returncode != 0:
        return None
    out = (res.stdout or res.stderr or "").strip().splitlines()
    return redact_text(out[0], max_len=100) if out else None


def _systemctl_active(unit: str, *, user: bool = False) -> str | None:
    exe = shutil.which("systemctl")
    if not exe:
        return None
    cmd = [exe, "--user", "is-active", unit] if user else [exe, "is-active", unit]
    try:
        res = subprocess.run(cmd, capture_output=True, text=True,
                             timeout=2.0, stdin=subprocess.DEVNULL)
    except (OSError, subprocess.SubprocessError):
        return None
    out = (res.stdout or res.stderr or "").strip().splitlines()
    return redact_text(out[0], max_len=40) if out else None


def _helper_present() -> str | None:
    from ..backends.util import HELPER_PATHS
    for p in HELPER_PATHS:
        if os.path.exists(p):
            return p
    return None


def _extension_installed() -> bool:
    xdg_data = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share")
    return any(
        (base / "gnome-shell/extensions" / _EXT_UUID / "metadata.json").is_file()
        for base in (xdg_data, Path("/usr/share"), Path("/usr/local/share"))
    )


def collect_diagnostics(ctl, *, fake: bool = False) -> dict:
    """Collect a read-only, sanitized diagnostic snapshot (never reads serials/UUIDs/MACs)."""
    from ..controller import FAKE_ROOT_ENV
    is_fake = fake or bool(os.environ.get(FAKE_ROOT_ENV))
    dmi = {}
    if not is_fake:
        for key in ("sys_vendor", "product_name", "bios_version"):
            val = _read_first(_DMI_DIR / key)
            if val:
                dmi[key] = val

    raw_caps = ctl.capabilities()
    caps = {}
    for k, info in raw_caps.items():
        caps[k] = {
            "available": bool(info.get("available")),
            "backend": info.get("backend"),
            "fallbacks": list(info.get("fallbacks") or []),
            "unavailable": {
                b: redact_text(why, max_len=200)
                for b, why in (info.get("unavailable") or {}).items() if why
            },
            "notes": {
                b: redact_text(note, max_len=200)
                for b, note in (info.get("notes") or {}).items() if note
            },
        }

    tools: dict[str, object] = {}
    if not is_fake:
        tools["asusctl"] = (
            _cmd_version(["asusctl", "info"])
            or _cmd_version(["asusctl", "--version"])
        )
        tools["supergfxctl"] = _cmd_version(["supergfxctl", "--version"])
        tools["gnome_shell"] = _cmd_version(["gnome-shell", "--version"])
        tools["polkit_helper"] = _helper_present()
        tools["extension_installed"] = _extension_installed()
        tools["services"] = {
            "asusd": _systemctl_active("asusd.service"),
            "supergfxd": _systemctl_active("supergfxd.service"),
            "power_profiles": (
                _systemctl_active("power-profiles-daemon.service")
                or _systemctl_active("tuned-ppd.service")
            ),
            "asusiusd": _systemctl_active("asusiusd.service", user=True),
        }

    return {
        "asusius_version": __version__,
        "mode": "fake" if is_fake else "hardware",
        "os": _os_pretty(),
        "kernel": platform.release(),
        "machine": platform.machine(),
        "python": platform.python_version(),
        "desktop": redact_text(os.environ.get("XDG_CURRENT_DESKTOP") or "", max_len=80) or None,
        "session_type": redact_text(os.environ.get("XDG_SESSION_TYPE") or "", max_len=40) or None,
        "hardware": dmi,
        "tools": tools,
        "capabilities": caps,
    }


def format_diagnostics(report: dict) -> str:
    """Format a diagnostic snapshot into concise plain text for bug reports."""
    lines = [
        f"Asusius {report['asusius_version']} ({report['mode']})",
        f"OS: {report['os']} | Kernel: {report['kernel']} ({report['machine']}) | "
        f"Python: {report['python']}",
    ]
    if report.get("desktop") or report.get("session_type"):
        desk = report.get("desktop") or "-"
        sess = report.get("session_type") or "-"
        lines.append(f"Session: {desk} ({sess})")
    hw = report.get("hardware") or {}
    if hw:
        lines.append(
            f"Hardware: {hw.get('sys_vendor', '?')} {hw.get('product_name', '?')} "
            f"(BIOS {hw.get('bios_version', '?')})"
        )
    tools = report.get("tools") or {}
    if tools:
        svcs = tools.get("services") or {}
        lines.append(
            f"Tools: asusctl={tools.get('asusctl') or 'missing'} | "
            f"supergfxctl={tools.get('supergfxctl') or 'missing'} | "
            f"gnome-shell={tools.get('gnome_shell') or 'missing'}"
        )
        lines.append(
            f"Services: asusd={svcs.get('asusd') or '?'} | "
            f"supergfxd={svcs.get('supergfxd') or '?'} | "
            f"ppd={svcs.get('power_profiles') or '?'} | "
            f"asusiusd={svcs.get('asusiusd') or '?'}"
        )
        lines.append(
            f"Integration: helper={tools.get('polkit_helper') or 'not installed'} | "
            f"extension={'installed' if tools.get('extension_installed') else 'not installed'}"
        )
    lines.append("Capabilities:")
    for k, info in (report.get("capabilities") or {}).items():
        if info.get("available"):
            fb = f" (fallbacks: {', '.join(info['fallbacks'])})" if info.get("fallbacks") else ""
            lines.append(f"  [ok] {k}: {info.get('backend')}{fb}")
        else:
            why = "; ".join(f"{b}: {r}" for b, r in (info.get("unavailable") or {}).items())
            lines.append(f"  [--] {k}: {why or 'unavailable'}")
    return "\n".join(lines)
