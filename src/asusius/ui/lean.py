# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Process-wide memory discipline for the GUI.

Renderer: GTK's GL renderers load the whole Mesa stack (libgallium + libLLVM) and, through
GLVND, NVIDIA's EGL libraries: about 110 MB of resident memory in this process for an app
that redraws a few small charts once or twice a second. The Cairo renderer draws the same
widgets in software with none of that, so it is the default here. Set GSK_RENDERER
yourself (or ASUSIUS_RENDERER=gl) to choose another; docs/PERFORMANCE.md has numbers.
"""
from __future__ import annotations

import ctypes
import os
import re
from pathlib import Path

RENDERER_ENV = "ASUSIUS_RENDERER"
_VULKAN_ICD_DIRS = ("/etc/vulkan/icd.d", "/usr/share/vulkan/icd.d")
_EGL_VENDOR_DIRS = ("/etc/glvnd/egl_vendor.d", "/usr/share/glvnd/egl_vendor.d")
_CARD_RE = re.compile(r"^card\d+$")


def _glob_sorted(dirs: tuple[str, ...] | list[str | Path], pattern: str,
                 *, exclude_substr: str | None = None) -> list[str]:
    seen: set[str] = set()
    found: list[str] = []
    for raw in dirs:
        d = Path(raw)
        if not d.is_dir():
            continue
        for match in sorted(d.glob(pattern)):
            if not match.is_file():
                continue
            s = str(match)
            if exclude_substr and exclude_substr in match.name.lower():
                continue
            if s not in seen:
                seen.add(s)
                found.append(s)
    return found


def find_intel_vulkan_icds(
    dirs: tuple[str, ...] | list[str | Path] = _VULKAN_ICD_DIRS,
) -> list[str]:
    """Return sorted Intel Vulkan ICD JSON paths across distro layouts."""
    return _glob_sorted(dirs, "intel_icd*.json")


def find_mesa_egl_vendors(dirs: tuple[str, ...] | list[str | Path] = _EGL_VENDOR_DIRS) -> list[str]:
    """Return sorted Mesa GLVND EGL vendor JSON paths, excluding NVIDIA."""
    return _glob_sorted(dirs, "*mesa*.json", exclude_substr="nvidia")


def find_intel_drm_device_id(drm_root: Path = Path("/sys/class/drm")) -> str | None:
    """Return `<vendor>:<device>!` (`8086:<dev>!`) for an Intel DRM primary card, if present."""
    if not drm_root.is_dir():
        return None
    for entry in sorted(drm_root.iterdir(), key=lambda p: p.name):
        if not _CARD_RE.match(entry.name):
            continue
        dev_dir = entry / "device"
        try:
            vendor = (dev_dir / "vendor").read_text(encoding="utf-8").strip().lower()
            device = (dev_dir / "device").read_text(encoding="utf-8").strip().lower()
        except OSError:
            continue
        if vendor == "0x8086":
            dev_hex = device[2:] if device.startswith("0x") else device
            if dev_hex and all(c in "0123456789abcdef" for c in dev_hex):
                return f"8086:{dev_hex}!"
    return None


def choose_renderer(*, drm_root: Path | None = None,
                    vulkan_dirs: tuple[str, ...] | list[str | Path] | None = None,
                    egl_dirs: tuple[str, ...] | list[str | Path] | None = None) -> str:
    """Call before GTK opens the display. Returns the renderer in effect."""
    if os.environ.get("GSK_RENDERER"):
        return os.environ["GSK_RENDERER"]
    want = os.environ.get(RENDERER_ENV, "cairo").strip().lower()
    if want == "intel-vulkan":
        icds = find_intel_vulkan_icds(vulkan_dirs if vulkan_dirs is not None else _VULKAN_ICD_DIRS)
        if icds:
            joined = ":".join(icds)
            os.environ["VK_DRIVER_FILES"] = joined
            os.environ["VK_ICD_FILENAMES"] = joined
            drm_dir = drm_root if drm_root is not None else Path("/sys/class/drm")
            dev_id = find_intel_drm_device_id(drm_dir)
            if dev_id:
                os.environ["MESA_VK_DEVICE_SELECT"] = dev_id
            egl_src = egl_dirs if egl_dirs is not None else _EGL_VENDOR_DIRS
            mesa_egls = find_mesa_egl_vendors(egl_src)
            if mesa_egls:
                os.environ["__EGL_VENDOR_LIBRARY_FILENAMES"] = ":".join(mesa_egls)
            os.environ["GSK_RENDERER"] = "vulkan"
            return "intel-vulkan"
        os.environ["GSK_RENDERER"] = "cairo"
        return "cairo"
    if want == "intel-ngl":
        mesa_egls = find_mesa_egl_vendors(egl_dirs if egl_dirs is not None else _EGL_VENDOR_DIRS)
        if mesa_egls:
            os.environ["__EGL_VENDOR_LIBRARY_FILENAMES"] = ":".join(mesa_egls)
            os.environ["GSK_RENDERER"] = "ngl"
            return "intel-ngl"
        os.environ["GSK_RENDERER"] = "cairo"
        return "cairo"
    if want in ("", "default", "gl", "ngl", "vulkan"):
        if want in ("gl", "ngl", "vulkan"):
            os.environ["GSK_RENDERER"] = want
        return want or "default"
    os.environ["GSK_RENDERER"] = "cairo"
    return "cairo"


_libc = None


def trim() -> None:
    """Give freed heap pages back to the kernel (glibc keeps them otherwise)."""
    global _libc
    try:
        if _libc is None:
            _libc = ctypes.CDLL("libc.so.6")
        _libc.malloc_trim(0)
    except (OSError, AttributeError):
        pass
