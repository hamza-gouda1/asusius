# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""dGPU Wake-Culprit Detector: identifies what holds the NVIDIA GPU out of D3cold.

Strict D3cold safety rule: NEVER initialize NVML (ctypes / libnvidia-ml.so.1) or call
nvidia-smi unless sysfs reports ``power/runtime_status == "active"``.
"""
from __future__ import annotations

import os
from pathlib import Path

from . import gpu_nvidia
from .pci import display_devices, runtime_state


def _on_ac(root: str) -> bool | None:
    base = Path(root) / "sys/class/power_supply"
    if not base.is_dir():
        return None
    for entry in sorted(base.iterdir()):
        try:
            if (entry / "type").read_text().strip() in ("Mains", "USB"):
                return (entry / "online").read_text().strip() == "1"
        except OSError:
            continue
    return None


def _fd_devices_for_pid(proc_pid: Path) -> list[str]:
    held: list[str] = []
    fd_dir = proc_pid / "fd"
    try:
        for fd_link in fd_dir.iterdir():
            try:
                target = os.readlink(fd_link)
            except OSError:
                continue
            if target.startswith(("/dev/nvidia", "/dev/dri/renderD")):
                if target not in held:
                    held.append(target)
    except OSError:
        pass
    return held


def _read_comm_and_cmd(proc_pid: Path) -> tuple[str, str]:
    comm = ""
    cmd = ""
    try:
        comm = (proc_pid / "comm").read_text(encoding="utf-8", errors="replace").strip()
    except OSError:
        pass
    try:
        raw = (proc_pid / "cmdline").read_bytes()
        cmd = raw.replace(b"\x00", b" ").decode("utf-8", errors="replace").strip()
    except OSError:
        pass
    return comm or str(proc_pid.name), cmd


def _nvml_active_pids(pci_addr: str) -> tuple[float | None, dict[int, tuple[str, int | None]]]:
    power_w = None
    pids: dict[int, tuple[str, int | None]] = {}
    try:
        nvml = gpu_nvidia.Nvml()
    except OSError:
        return None, pids
    try:
        if not nvml.init():
            return None, pids
        h = nvml.handle(pci_addr)
        if not h:
            return None, pids
        mw = nvml._call("nvmlDeviceGetPowerUsage", h) if hasattr(nvml, "_call") else None
        if mw is not None:
            power_w = round(mw / 1000.0, 2)
        if hasattr(nvml, "running_processes"):
            for p in nvml.running_processes(h):
                pids[int(p["pid"])] = (str(p.get("kind") or "compute"), p.get("vram_bytes"))
    except Exception:
        pass
    finally:
        nvml.shutdown()
    return power_w, pids


def detect_dgpu_culprits(root: str = "/") -> dict:
    """Return a JSON-safe wake-culprit report without ever waking a sleeping GPU."""
    from ..agent.sanitize import clean, untrusted

    devs = display_devices(root)
    nvidia = next((d for d in devs if (d.get("vendor") or "").lower() == "0x10de"), None)
    on_ac = _on_ac(root)
    if nvidia is None:
        return {
            "present": False,
            "pci_addr": None,
            "runtime_status": None,
            "power_state": None,
            "dgpu_active": False,
            "on_ac": on_ac,
            "power_w": None,
            "culprits": [],
            "note": "No discrete NVIDIA GPU found under /sys/bus/pci/devices",
        }

    rt_status, pstate = runtime_state(nvidia["dir"])
    dgpu_active = rt_status == "active"
    if not dgpu_active:
        return {
            "present": True,
            "pci_addr": nvidia["addr"],
            "runtime_status": rt_status,
            "power_state": pstate,
            "dgpu_active": False,
            "on_ac": on_ac,
            "power_w": None,
            "culprits": [],
            "note": "dGPU is sleeping (NVML/device probe skipped to preserve D3cold)",
        }

    power_w = None
    nvml_pids: dict[int, tuple[str, int | None]] = {}
    if root == "/":
        power_w, nvml_pids = _nvml_active_pids(nvidia["addr"])

    proc_root = Path(root) / "proc"
    by_pid: dict[int, dict] = {}
    if proc_root.is_dir():
        for entry in proc_root.iterdir():
            if not entry.name.isdigit():
                continue
            pid = int(entry.name)
            fds = _fd_devices_for_pid(entry)
            if not fds and pid not in nvml_pids:
                continue
            comm, cmd = _read_comm_and_cmd(entry)
            kind, vram = nvml_pids.get(pid, (None, None))
            has_nv = any(f.startswith("/dev/nvidia") for f in fds) or pid in nvml_pids
            penalty = 8.0 if (vram or has_nv) else 1.5
            by_pid[pid] = {
                "pid": pid,
                "name": untrusted(comm, 64)[0],
                "cmdline": clean(cmd, 128),
                "app_id": None,
                "vram_bytes": vram,
                "nvml_kind": kind,
                "held_devices": fds,
                "estimated_penalty_w": penalty,
                "reason": "active NVML context" if pid in nvml_pids
                else f"open descriptor: {', '.join(fds)}",
            }

    for pid, (kind, vram) in nvml_pids.items():
        if pid not in by_pid:
            comm, cmd = _read_comm_and_cmd(proc_root / str(pid))
            by_pid[pid] = {
                "pid": pid,
                "name": untrusted(comm, 64)[0],
                "cmdline": clean(cmd, 128),
                "app_id": None,
                "vram_bytes": vram,
                "nvml_kind": kind,
                "held_devices": [],
                "estimated_penalty_w": 8.0,
                "reason": "active NVML context",
            }

    culprits = sorted(
        by_pid.values(),
        key=lambda c: (-float(c["estimated_penalty_w"]), int(c["pid"])),
    )
    return {
        "present": True,
        "pci_addr": nvidia["addr"],
        "runtime_status": rt_status,
        "power_state": pstate,
        "dgpu_active": True,
        "on_ac": on_ac,
        "power_w": power_w,
        "culprits": culprits,
        "note": (
            f"{len(culprits)} process(es) holding dGPU active"
            if culprits
            else "dGPU active without user-space holders (kernel/display/ACPI cooldown)"
        ),
    }
