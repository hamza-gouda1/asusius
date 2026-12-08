# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) Hamza Gouda
"""Unified Power Scenarios & persistent Smart Game Mode snapshot/restore."""
from __future__ import annotations

import copy
import json
import os
import re
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path

from .errors import AsusiusError, ValidationError
from .models import Profile

_ID_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,47}$")
_PPT_RE = re.compile(r"^[a-z0-9_]{1,40}$")
_EPP_VALUES = ("default", "performance", "balance_performance", "balance_power", "power")
STATE_DIR_ENV = "ASUSIUS_STATE_DIR"


def state_dir() -> Path:
    if os.environ.get(STATE_DIR_ENV):
        return Path(os.environ[STATE_DIR_ENV])
    from ..controller import FAKE_ROOT_ENV
    fake = os.environ.get(FAKE_ROOT_ENV)
    if fake:
        return Path(fake) / "fake-cache"
    base = os.environ.get("XDG_STATE_HOME") or str(Path.home() / ".local/state")
    return Path(base) / "asusius"


@dataclass
class PowerScenario:
    id: str
    name: str
    profile: Profile
    description: str = ""
    cpu_epp: str | None = None
    turbo_boost: bool | None = None
    ppt_limits: dict[str, int] = field(default_factory=dict)
    fan_curve_preset: str | None = None
    kbd_brightness: int | None = None
    charge_limit: int | None = None
    builtin: bool = False

    def validate(self) -> PowerScenario:
        if not _ID_RE.match(self.id or ""):
            raise ValidationError(f"invalid scenario id {self.id!r}")
        if not self.name or len(self.name) > 64:
            raise ValidationError("scenario name must be 1..=64 chars")
        if self.cpu_epp is not None and self.cpu_epp not in _EPP_VALUES:
            raise ValidationError(f"unknown cpu_epp {self.cpu_epp!r}")
        if self.charge_limit is not None:
            lim = int(self.charge_limit)
            if not (20 <= lim <= 100):
                raise ValidationError(f"charge limit must be between 20 and 100, got {lim}")
        if self.kbd_brightness is not None and not (0 <= int(self.kbd_brightness) <= 255):
            raise ValidationError("kbd_brightness must be 0..=255")
        for k, v in self.ppt_limits.items():
            if not _PPT_RE.match(k):
                raise ValidationError(f"invalid ppt limit name {k!r}")
            if not (0 <= int(v) <= 500):
                raise ValidationError(f"ppt limit {k}={v} outside 0..=500")
        return self

    def to_dict(self) -> dict:
        d = asdict(self)
        d["profile"] = self.profile.value
        return d

    @classmethod
    def from_dict(cls, raw: dict) -> PowerScenario:
        return cls(
            id=str(raw["id"]),
            name=str(raw["name"]),
            description=str(raw.get("description") or ""),
            profile=Profile.parse(raw["profile"]),
            cpu_epp=raw.get("cpu_epp"),
            turbo_boost=raw.get("turbo_boost"),
            ppt_limits={str(k): int(v) for k, v in (raw.get("ppt_limits") or {}).items()},
            fan_curve_preset=raw.get("fan_curve_preset"),
            kbd_brightness=raw.get("kbd_brightness"),
            charge_limit=raw.get("charge_limit"),
            builtin=bool(raw.get("builtin", False)),
        ).validate()


def builtin_scenarios() -> list[PowerScenario]:
    return [
        PowerScenario(
            id="quiet-study",
            name="Quiet Study",
            description="Minimum acoustics and maximum battery runtime for light work.",
            profile=Profile.QUIET,
            cpu_epp="power",
            turbo_boost=False,
            fan_curve_preset="quiet",
            kbd_brightness=1,
            charge_limit=80,
            builtin=True,
        ),
        PowerScenario(
            id="balanced",
            name="Balanced",
            description="Responsive daily driver balancing thermals, acoustics, and boost.",
            profile=Profile.BALANCED,
            cpu_epp="balance_performance",
            turbo_boost=True,
            fan_curve_preset="balanced",
            builtin=True,
        ),
        PowerScenario(
            id="docked-max",
            name="Docked Max",
            description="Full sustained CPU/GPU thermal headroom for gaming or heavy compiles.",
            profile=Profile.PERFORMANCE,
            cpu_epp="performance",
            turbo_boost=True,
            fan_curve_preset="performance",
            kbd_brightness=3,
            builtin=True,
        ),
    ]


def snapshot_path() -> Path:
    return state_dir() / "active-scenario.json"


def capture_snapshot(ctl, sc: PowerScenario, *, source: str = "manual",
                     pid: int | None = None) -> dict:
    prev_prof = None
    prev_charge = None
    prev_kbd = None
    try:
        prev_prof = ctl.get_profile()[0].value
    except AsusiusError:
        pass
    try:
        prev_charge = ctl.get_battery_threshold()[0]
    except AsusiusError:
        pass
    try:
        prev_kbd = ctl.read_kbd_brightness() if hasattr(ctl, "read_kbd_brightness") else None
    except AsusiusError:
        pass
    return {
        "version": 1,
        "scenario_id": sc.id,
        "source": source,
        "activated_ts": int(time.time()),
        "pid": pid,
        "prev_profile": prev_prof,
        "prev_cpu_epp": None,
        "prev_turbo_boost": None,
        "prev_ppt_limits": {},
        "prev_kbd_brightness": prev_kbd,
        "prev_charge_limit": prev_charge,
    }


def apply_scenario(ctl, scenario_id: str, *, dry_run: bool = False,
                   custom: list[PowerScenario] | None = None,
                   source: str = "manual") -> dict:
    all_sc = {s.id: s for s in builtin_scenarios()}
    for c in custom or []:
        all_sc[c.id] = c
    sc = all_sc.get(scenario_id)
    if sc is None:
        raise ValidationError(f"unknown scenario {scenario_id!r}")
    if not dry_run:
        from ..automation.config import write_json_atomic
        snap = capture_snapshot(ctl, sc, source=source)
        write_json_atomic(snapshot_path(), snap)
        ctl.set_profile(sc.profile)
        if sc.charge_limit is not None:
            try:
                ctl.set_battery_threshold(sc.charge_limit)
            except AsusiusError:
                pass
    return {
        "ok": True,
        "dry_run": dry_run,
        "scenario": copy.deepcopy(sc.to_dict()),
    }


def restore_scenario(ctl, *, dry_run: bool = False) -> dict:
    p = snapshot_path()
    if not p.exists():
        return {"ok": True, "dry_run": dry_run, "restored": False}
    try:
        snap = json.loads(p.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        if not dry_run:
            p.unlink(missing_ok=True)
        return {"ok": True, "dry_run": dry_run, "restored": False}
    if not dry_run:
        if snap.get("prev_profile"):
            try:
                ctl.set_profile(Profile.parse(snap["prev_profile"]))
            except AsusiusError:
                pass
        if snap.get("prev_charge_limit") is not None:
            try:
                ctl.set_battery_threshold(int(snap["prev_charge_limit"]))
            except AsusiusError:
                pass
        p.unlink(missing_ok=True)
    return {
        "ok": True,
        "dry_run": dry_run,
        "restored": True,
        "previous": snap,
    }
