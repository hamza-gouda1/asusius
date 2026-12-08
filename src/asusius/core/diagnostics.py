# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Sanitized, read-only system diagnostic collection for bug and hardware reports."""
from __future__ import annotations

import os
import platform
import re
import shutil
import socket
import subprocess
from pathlib import Path

from .. import __version__

_CTRL_RE = re.compile(r"[\x00-\x1f\x7f]")
_HOME_SEG_RE = re.compile(r"(/home/)([^/\s'\"]+)")
_MAC_RE = re.compile(r"(?:[0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}\b")
_UUID_RE = re.compile(
    r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"
)
_IPV4_RE = re.compile(
    r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b"
)
_IPV6_RE = re.compile(r"\b(?:[0-9a-fA-F]{1,4}:){2,7}[0-9a-fA-F]{0,4}\b")
_SERIAL_KV_RE = re.compile(
    r"(?i)\b(serial(?:_number)?|board_serial|product_serial|chassis_serial"
    r"|product_uuid|machine-id)\s*[:=]\s*[^\s,;]+"
)
_DMI_DIR = Path("/sys/class/dmi/id")
_EXT_UUID = "asusius-quick@hamza-gouda"


def redact_text(text: object, *, max_len: int = 400, extra_tokens: list[str] | None = None) -> str:
    """Redact hostnames, usernames, home paths, UUIDs, MACs, IPs, serials, and controls."""
    if text is None:
        return ""
    s = str(text)
    home = os.environ.get("HOME") or os.path.expanduser("~")
    if home and home not in ("/", "~"):
        s = s.replace(home, "~")
    s = _HOME_SEG_RE.sub(r"\1<user>", s)
    user = os.environ.get("USER") or os.environ.get("LOGNAME") or ""
    if len(user) >= 3 and user not in ("root", "user", "asus", "linux"):
        s = re.sub(rf"(?<![A-Za-z0-9_-]){re.escape(user)}(?![A-Za-z0-9_-])", "<user>", s)
    try:
        host = socket.gethostname().strip()
    except OSError:
        host = ""
    if len(host) >= 2 and host != "localhost":
        s = re.sub(rf"(?<![A-Za-z0-9_.-]){re.escape(host)}(?![A-Za-z0-9_.-])", "<hostname>", s)
    for tok in extra_tokens or ():
        t = (tok or "").strip()
        if len(t) >= 4:
            s = s.replace(t, "<serial>")
    s = _SERIAL_KV_RE.sub(r"\1=<redacted>", s)
    s = _UUID_RE.sub("<uuid>", s)
    s = _MAC_RE.sub("<mac>", s)
    s = _IPV4_RE.sub("<ip>", s)
    s = _IPV6_RE.sub("<ip6>", s)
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


def hardware_report(ctl, *, fmt: str = "markdown") -> dict | str:
    """Generate a PII-scrubbed hardware compatibility & quirk report."""
    from .quirks import match_dmi, read_dmi

    root = Path(os.environ.get("ASUSIUS_FAKE_ROOT") or "/")
    dmi = read_dmi(root)
    quirk = match_dmi(dmi)
    diag = collect_diagnostics(ctl)
    payload = {
        "asusius_version": diag["asusius_version"],
        "os": diag["os"],
        "kernel": diag["kernel"],
        "machine": diag["machine"],
        "dmi": {
            "sys_vendor": redact_text(dmi.sys_vendor, max_len=120),
            "product_name": redact_text(dmi.product_name, max_len=120),
            "board_name": redact_text(dmi.board_name, max_len=120),
            "bios_version": redact_text(dmi.bios_version, max_len=120),
        },
        "quirk_profile": {
            "id": quirk.get("id"),
            "family": quirk.get("family"),
            "cpu_platform": quirk.get("cpu_platform"),
            "firmware_driver": quirk.get("firmware_driver"),
            "rgb_topology": quirk.get("rgb_topology"),
            "supports_fan_curves": quirk.get("supports_fan_curves"),
            "supports_mux": quirk.get("supports_mux"),
        },
        "capabilities": diag["capabilities"],
    }
    if fmt == "json":
        return payload
    lines = [
        f"## Asusius {payload['asusius_version']} Hardware Report",
        f"- **Model**: {payload['dmi']['sys_vendor'] or '?'} "
        f"{payload['dmi']['product_name'] or '?'} ({payload['dmi']['board_name'] or '?'})",
        f"- **BIOS**: {payload['dmi']['bios_version'] or '?'}",
        f"- **OS / Kernel**: {payload['os']} | {payload['kernel']} ({payload['machine']})",
        f"- **Quirk Profile**: `{quirk.get('id')}` "
        f"({quirk.get('cpu_platform')}, {quirk.get('firmware_driver')}, "
        f"RGB: {quirk.get('rgb_topology')})",
        "",
        "| Capability | Available | Backend |",
        "| --- | --- | --- |",
    ]
    for cap, info in payload["capabilities"].items():
        avail = "yes" if info.get("available") else "no"
        backend = info.get("backend") or "-"
        lines.append(f"| `{cap}` | {avail} | {backend} |")
    return "\n".join(lines)
