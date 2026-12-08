# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Battery health & power draw time-series JSONL analytics store."""
from __future__ import annotations

import contextlib
import fcntl
import json
import os
import stat
from dataclasses import asdict, dataclass
from pathlib import Path

from ..core.scenarios import state_dir

ANALYTICS_MAX_BYTES = 1 << 20
_MAX_LINE = 4096


def analytics_path() -> Path:
    return state_dir() / "power_analytics.jsonl"


@dataclass
class PowerSample:
    ts: float
    on_ac: bool = False
    battery_pct: float | None = None
    watts: float | None = None
    energy_full_uwh: int | None = None
    energy_full_design_uwh: int | None = None
    cycle_count: int | None = None
    profile: str | None = None
    scenario: str | None = None
    dgpu_active: bool = False

    def is_valid(self) -> bool:
        import math
        if not math.isfinite(self.ts) or self.ts <= 0:
            return False
        if self.battery_pct is not None and not (0.0 <= self.battery_pct <= 100.0):
            return False
        if self.watts is not None and (
            not math.isfinite(self.watts) or not (0.0 <= self.watts <= 500.0)
        ):
            return False
        return True

    def to_dict(self) -> dict:
        return asdict(self)


class AnalyticsStore:
    def __init__(self, path: Path | None = None) -> None:
        self.path = path or analytics_path()

    def append(self, sample: PowerSample) -> None:
        if not sample.is_valid():
            raise ValueError("invalid PowerSample")
        self.path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        line = json.dumps(sample.to_dict(), separators=(",", ":"), allow_nan=False) + "\n"
        fd = os.open(
            self.path,
            os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW | os.O_CLOEXEC,
            0o600,
        )
        try:
            st = os.fstat(fd)
            if not stat.S_ISREG(st.st_mode):
                raise OSError("analytics path is not a regular file")
            fcntl.flock(fd, fcntl.LOCK_EX)
            if st.st_size + len(line) > ANALYTICS_MAX_BYTES and st.st_size > 0:
                os.replace(self.path, self.path.with_name(self.path.name + ".1"))
                os.close(fd)
                fd = os.open(
                    self.path,
                    os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW | os.O_CLOEXEC,
                    0o600,
                )
                fcntl.flock(fd, fcntl.LOCK_EX)
            os.write(fd, line.encode("utf-8"))
            os.fsync(fd)
        finally:
            with contextlib.suppress(OSError):
                fcntl.flock(fd, fcntl.LOCK_UN)
            os.close(fd)

    def read_since(self, min_ts: float | None = None, limit: int = 2000) -> list[PowerSample]:
        files = [self.path.with_name(self.path.name + ".1"), self.path]
        out: list[PowerSample] = []
        for f in files:
            if not f.is_file():
                continue
            try:
                fd = os.open(f, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
            except OSError:
                continue
            try:
                with os.fdopen(fd, "r", encoding="utf-8", errors="replace") as fh:
                    for line in fh:
                        if not line.strip() or len(line) > _MAX_LINE:
                            continue
                        try:
                            raw = json.loads(line)
                            s = PowerSample(
                                ts=float(raw["ts"]),
                                on_ac=bool(raw.get("on_ac", False)),
                                battery_pct=raw.get("battery_pct"),
                                watts=raw.get("watts"),
                                energy_full_uwh=raw.get("energy_full_uwh"),
                                energy_full_design_uwh=raw.get("energy_full_design_uwh"),
                                cycle_count=raw.get("cycle_count"),
                                profile=raw.get("profile"),
                                scenario=raw.get("scenario"),
                                dgpu_active=bool(raw.get("dgpu_active", False)),
                            )
                        except (KeyError, TypeError, ValueError):
                            continue
                        if s.is_valid() and (min_ts is None or s.ts >= min_ts):
                            out.append(s)
            except OSError:
                continue
        if len(out) > limit:
            out = out[-limit:]
        return out


def _avg(vals: list[float]) -> float | None:
    return round(sum(vals) / len(vals), 2) if vals else None


def summarize_samples(
    samples: list[PowerSample],
    current_battery_pct: float | None = None,
    design_wh: float | None = None,
) -> dict:
    discharging = [s for s in samples if not s.on_ac and s.watts is not None and s.watts > 0]
    all_w = [s.watts for s in discharging if s.watts is not None]
    dgpu_on = [s.watts for s in discharging if s.dgpu_active and s.watts is not None]
    dgpu_off = [s.watts for s in discharging if not s.dgpu_active and s.watts is not None]
    by_prof: dict[str, list[float]] = {}
    for s in discharging:
        if s.profile and s.watts is not None:
            by_prof.setdefault(s.profile, []).append(s.watts)
    avg_w = _avg(all_w)
    est_h = None
    if avg_w and avg_w > 0 and design_wh and current_battery_pct is not None:
        est_h = round((design_wh * (current_battery_pct / 100.0)) / avg_w, 2)
    return {
        "total_samples": len(samples),
        "discharging_samples": len(discharging),
        "avg_discharge_watts": avg_w,
        "dgpu_active_avg_watts": _avg(dgpu_on),
        "dgpu_sleeping_avg_watts": _avg(dgpu_off),
        "by_profile": [
            {
                "key": k,
                "sample_count": len(vs),
                "avg_watts": round(sum(vs) / len(vs), 2),
                "min_watts": round(min(vs), 2),
                "max_watts": round(max(vs), 2),
            }
            for k, vs in sorted(by_prof.items())
        ],
        "estimated_hours_at_current": est_h,
    }
