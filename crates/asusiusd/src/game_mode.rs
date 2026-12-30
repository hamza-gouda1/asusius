// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use std::time::{SystemTime, UNIX_EPOCH};

use asusius_core::config::{
    preserve_malformed_snapshot, save_recovery_snapshot, write_json_atomic,
};
use asusius_core::models::Profile;
use asusius_core::scenarios::{
    build_scenario_plan, GameModeConfig, PowerScenario, ScenarioCapabilities,
    ScenarioFieldConflict, ScenarioFieldStatus, ScenarioOwner, ScenarioPlan, ScenarioRestoreReport,
    ScenarioSnapshot,
};
use asusius_sys::dbus::{asusd_is_running, DbusTransport};
use asusius_sys::procs::ProcEntry;
use asusius_sys::sysfs::SysfsBackend;

const DEFAULT_GAME_MARKERS: [&str; 12] = [
    "gamescope",
    "wine64-preloader",
    "wine-preloader",
    "proton",
    "lutris",
    "heroic",
    "retroarch",
    "yuzu",
    "ryujinx",
    "rpcs3",
    "dolphin-emu",
    "pcsx2-qt",
];

/// Parse `NoNewPrivs:\t1` from `/proc/self/status` so systemd-sandboxed daemons skip pkexec cleanly.
pub fn has_no_new_privs_from_text(proc_status: &str) -> bool {
    for line in proc_status.lines() {
        if let Some(rest) = line.strip_prefix("NoNewPrivs:") {
            return rest.trim() == "1";
        }
    }
    false
}

pub fn detect_scenario_capabilities(sysfs: &SysfsBackend) -> ScenarioCapabilities {
    let available_ppt_limits = sysfs
        .get_limits()
        .unwrap_or_default()
        .into_iter()
        .map(|l| l.name)
        .collect();
    ScenarioCapabilities {
        profile: sysfs.get_profile().is_ok(),
        cpu_epp: sysfs.get_cpu_epp().is_some(),
        turbo_boost: sysfs.get_turbo_boost().is_some(),
        kbd_brightness: sysfs.get_kbd_brightness().is_ok(),
        charge_limit: sysfs.get_battery_threshold().is_ok(),
        fan_curve_preset: false,
        available_ppt_limits,
        service_running: true,
    }
}

pub fn current_no_new_privs() -> bool {
    fs::read_to_string("/proc/self/status")
        .map(|t| has_no_new_privs_from_text(&t))
        .unwrap_or(false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameMatch {
    pub pid: u32,
    pub process: String,
    pub cmdline: String,
}

pub fn find_running_game(procs: &[ProcEntry], cfg: &GameModeConfig) -> Option<GameMatch> {
    // 1. Check explicit per-game override keys first so specific titles beat Steam wrappers like `reaper`.
    let mut best_override: Option<(usize, &ProcEntry)> = None;
    for p in procs {
        if p.kthread {
            continue;
        }
        let name_l = p.name.trim().to_ascii_lowercase();
        let cmd_l = p.cmdline.to_ascii_lowercase();
        for pat in cfg.per_game_scenarios.keys() {
            let pl = pat.trim().to_ascii_lowercase();
            if !pl.is_empty()
                && (name_l == pl || cmd_l.contains(&pl))
                && best_override.is_none_or(|(blen, _)| pl.len() > blen)
            {
                best_override = Some((pl.len(), p));
            }
        }
    }
    if let Some((_, p)) = best_override {
        return Some(GameMatch {
            pid: p.pid,
            process: p.name.clone(),
            cmdline: p.cmdline.clone(),
        });
    }

    let mut custom: BTreeSet<String> = cfg
        .custom_process_names
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    for m in DEFAULT_GAME_MARKERS {
        custom.insert(m.to_string());
    }

    for p in procs {
        if p.kthread {
            continue;
        }
        let name_l = p.name.trim().to_ascii_lowercase();
        let cmd_l = p.cmdline.to_ascii_lowercase();
        if custom.contains(&name_l) {
            return Some(GameMatch {
                pid: p.pid,
                process: p.name.clone(),
                cmdline: p.cmdline.clone(),
            });
        }
        if cmd_l.contains("steamapps/common/") || cmd_l.contains("/reaper ") {
            return Some(GameMatch {
                pid: p.pid,
                process: p.name.clone(),
                cmdline: p.cmdline.clone(),
            });
        }
        for pat in &cfg.custom_process_names {
            let pl = pat.trim().to_ascii_lowercase();
            if !pl.is_empty() && (name_l == pl || cmd_l.contains(&pl)) {
                return Some(GameMatch {
                    pid: p.pid,
                    process: p.name.clone(),
                    cmdline: p.cmdline.clone(),
                });
            }
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameModeTransition {
    Unchanged,
    Activated(String),
    Restored(String),
    RecoveredCrash(String),
    Failed(String),
}

pub struct GameModeController {
    snapshot_path: PathBuf,
    first_seen_game_ts: Option<f64>,
    last_seen_game_ts: Option<f64>,
    active: Option<ScenarioSnapshot>,
    pending_recovery: bool,
    pub no_new_privs: bool,
    pub last_degraded_reason: Option<String>,
    pub last_restore_report: Option<ScenarioRestoreReport>,
    pub last_apply_plan: Option<ScenarioPlan>,
}

impl GameModeController {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            snapshot_path: state_dir.join("active-scenario.json"),
            first_seen_game_ts: None,
            last_seen_game_ts: None,
            active: None,
            pending_recovery: false,
            no_new_privs: current_no_new_privs(),
            last_degraded_reason: None,
            last_restore_report: None,
            last_apply_plan: None,
        }
    }

    pub fn last_restore_report(&self) -> Option<&ScenarioRestoreReport> {
        self.last_restore_report.as_ref()
    }

    pub fn last_apply_plan(&self) -> Option<&ScenarioPlan> {
        self.last_apply_plan.as_ref()
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn is_game_mode_active(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|s| s.effective_owner() == ScenarioOwner::GameMode)
    }

    pub fn active_owner(&self) -> Option<ScenarioOwner> {
        self.active.as_ref().map(ScenarioSnapshot::effective_owner)
    }

    pub fn active_scenario_id(&self) -> Option<&str> {
        self.active.as_ref().map(|s| s.scenario_id.as_str())
    }

    /// Clear a persisted Manual scenario snapshot if the hardware profile diverged externally.
    pub fn reconcile_external_profile(&mut self, observed: Option<Profile>) -> Option<String> {
        let obs = observed?;
        let diverged = self.active.as_ref().is_some_and(|s| {
            s.effective_owner() == ScenarioOwner::Manual
                && s.applied_profile.is_some_and(|applied| applied != obs)
        });
        if diverged {
            let id = self.active.take().map(|s| s.scenario_id);
            let _ = fs::remove_file(&self.snapshot_path);
            self.first_seen_game_ts = None;
            return id;
        }
        None
    }

    pub fn snapshot_path(&self) -> &Path {
        &self.snapshot_path
    }

    fn persist_unresolved_or_remove(
        &mut self,
        snap: &ScenarioSnapshot,
        rep: &ScenarioRestoreReport,
        keep_active: bool,
    ) -> std::result::Result<(), String> {
        if rep.failed_fields.is_empty() {
            let _ = fs::remove_file(&self.snapshot_path);
            return Ok(());
        }
        let failed_keys: BTreeSet<String> =
            rep.failed_fields.iter().map(|(k, _)| k.clone()).collect();
        let remaining = snap
            .unresolved_only(&failed_keys)
            .unwrap_or_else(|| snap.clone());
        let _ = save_recovery_snapshot(&self.snapshot_path, &remaining);
        if keep_active {
            self.active = Some(remaining);
        }
        let detail = rep
            .failed_fields
            .iter()
            .map(|(k, e)| format!("{k}: {e}"))
            .collect::<Vec<_>>()
            .join("; ");
        self.last_degraded_reason = Some(format!("Restore incomplete ({detail})"));
        Err(detail)
    }

    /// Recover any un-restored scenario snapshot left behind after SIGKILL / power loss.
    /// Manual presets remain active across daemon restarts; GameMode/CLI crash leftovers restore.
    pub async fn recover_on_startup(
        &mut self,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> GameModeTransition {
        let raw = match fs::read_to_string(&self.snapshot_path) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return GameModeTransition::Unchanged;
            }
            Err(e) => {
                let msg = format!(
                    "Couldn't read recovery snapshot {}: {e}",
                    self.snapshot_path.display()
                );
                self.last_degraded_reason = Some(msg.clone());
                return GameModeTransition::Failed(msg);
            }
        };
        let Ok(snap) = serde_json::from_str::<ScenarioSnapshot>(&raw) else {
            let now_ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if let Some(saved) = preserve_malformed_snapshot(&self.snapshot_path, now_ts) {
                self.last_degraded_reason = Some(format!(
                    "Malformed recovery snapshot preserved at {}",
                    saved.display()
                ));
            }
            return GameModeTransition::Unchanged;
        };
        if snap.effective_owner() == ScenarioOwner::Manual {
            self.active = Some(snap);
            let _ = self.reconcile_external_profile(sysfs.get_profile().ok());
            return GameModeTransition::Unchanged;
        }
        let rep = self.apply_restore(&snap, sysfs, dbus).await;
        if let Err(detail) = self.persist_unresolved_or_remove(&snap, &rep, false) {
            self.pending_recovery = true;
            return GameModeTransition::Failed(format!(
                "Crash recovery incomplete for {}: {detail}",
                snap.scenario_id
            ));
        }
        self.pending_recovery = false;
        GameModeTransition::RecoveredCrash(snap.scenario_id)
    }

    pub fn has_pending_recovery(&self) -> bool {
        self.pending_recovery
    }

    pub async fn step(
        &mut self,
        cfg: &GameModeConfig,
        scenarios: &[PowerScenario],
        procs: &[ProcEntry],
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
        now_s: f64,
    ) -> GameModeTransition {
        if self.pending_recovery && self.active.is_none() {
            let rec = self.recover_on_startup(sysfs, dbus).await;
            if matches!(rec, GameModeTransition::RecoveredCrash(_)) {
                return rec;
            }
            // Never overwrite an unresolved crash-recovery snapshot with a new Game Mode session.
            return GameModeTransition::Unchanged;
        }
        let on_ac = sysfs.on_ac();
        let disallowed_battery = cfg.require_ac && on_ac == Some(false);
        let gm = if cfg.enabled && !disallowed_battery {
            find_running_game(procs, cfg)
        } else {
            None
        };

        if let Some(m) = gm {
            self.last_seen_game_ts = Some(now_s);
            let first = *self.first_seen_game_ts.get_or_insert(now_s);
            if self.active.is_none() && (now_s - first) >= cfg.enter_debounce_s as f64 {
                let target_id = cfg.scenario_for_process(&m.process, &m.cmdline);
                if let Some(sc) = scenarios
                    .iter()
                    .find(|s| s.id == target_id)
                    .or_else(|| scenarios.iter().find(|s| s.id == cfg.scenario_id))
                {
                    let mut snap = self.capture_snapshot(
                        sc,
                        ScenarioOwner::GameMode,
                        Some(m.pid),
                        now_s,
                        sysfs,
                    );
                    if write_json_atomic(&self.snapshot_path, &snap, true).is_ok() {
                        self.apply_scenario(sc, &mut snap, sysfs, dbus).await;
                        let any_applied = self.last_apply_plan.as_ref().is_some_and(|p| {
                            p.steps
                                .iter()
                                .any(|s| s.status == ScenarioFieldStatus::Applied)
                        });
                        if !any_applied {
                            let _ = fs::remove_file(&self.snapshot_path);
                            return GameModeTransition::Failed(format!(
                                "No settings could be applied for preset '{}'.",
                                sc.name
                            ));
                        }
                        let _ = write_json_atomic(&self.snapshot_path, &snap, true);
                        self.active = Some(snap);
                        return GameModeTransition::Activated(sc.id.clone());
                    }
                }
            }
            return GameModeTransition::Unchanged;
        }

        self.first_seen_game_ts = None;
        if let Some(snap) = self.active.clone() {
            // Only GameMode-owned transitions exit automatically; Manual presets stay active
            // until the user explicitly restores, switches presets, or hands control back.
            if snap.effective_owner() != ScenarioOwner::GameMode {
                return GameModeTransition::Unchanged;
            }
            let last = self.last_seen_game_ts.unwrap_or(now_s);
            let immediate = !cfg.enabled || disallowed_battery;
            if immediate || (now_s - last) >= cfg.exit_debounce_s as f64 {
                let rep = self.apply_restore(&snap, sysfs, dbus).await;
                self.active = None;
                if let Err(detail) = self.persist_unresolved_or_remove(&snap, &rep, true) {
                    return GameModeTransition::Failed(format!(
                        "Failed to restore {}: {detail}",
                        snap.scenario_id
                    ));
                }
                return GameModeTransition::Restored(snap.scenario_id);
            }
        }
        GameModeTransition::Unchanged
    }

    /// Game Mode restores before sleep so suspend does not stay locked in high-power presets;
    /// explicit Manual presets persist across suspend/resume.
    pub async fn handle_prepare_for_sleep(
        &mut self,
        going_to_sleep: bool,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> GameModeTransition {
        if going_to_sleep && self.is_game_mode_active() {
            self.restore_on_shutdown(sysfs, dbus).await
        } else {
            GameModeTransition::Unchanged
        }
    }

    /// On daemon shutdown, Game Mode restores hardware state while Manual presets remain persisted.
    pub async fn restore_on_shutdown(
        &mut self,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> GameModeTransition {
        if !self.is_game_mode_active() {
            return GameModeTransition::Unchanged;
        }
        if let Some(snap) = self.active.take() {
            let rep = self.apply_restore(&snap, sysfs, dbus).await;
            self.first_seen_game_ts = None;
            if let Err(detail) = self.persist_unresolved_or_remove(&snap, &rep, false) {
                return GameModeTransition::Failed(format!(
                    "Failed to restore {} on shutdown: {detail}",
                    snap.scenario_id
                ));
            }
            return GameModeTransition::Restored(snap.scenario_id);
        }
        GameModeTransition::Unchanged
    }

    pub async fn apply_manual_scenario(
        &mut self,
        sc: &PowerScenario,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
        now_s: f64,
    ) -> GameModeTransition {
        if self.pending_recovery && self.active.is_none() {
            let rec = self.recover_on_startup(sysfs, dbus).await;
            if !matches!(rec, GameModeTransition::RecoveredCrash(_)) {
                return GameModeTransition::Failed(
                    "Couldn't recover the previous interrupted preset; refusing to overwrite its recovery snapshot.".into(),
                );
            }
        }
        let mut had_prev = false;
        if let Some(prev) = self.active.take() {
            let prev_rep = self.apply_restore(&prev, sysfs, dbus).await;
            if let Err(detail) = self.persist_unresolved_or_remove(&prev, &prev_rep, true) {
                return GameModeTransition::Failed(format!(
                    "Couldn't restore previous preset before switching ({detail})."
                ));
            }
            had_prev = !prev_rep.restored_fields.is_empty();
        }
        self.first_seen_game_ts = None;
        let mut snap = self.capture_snapshot(sc, ScenarioOwner::Manual, None, now_s, sysfs);
        if let Err(e) = save_recovery_snapshot(&self.snapshot_path, &snap) {
            let msg = if had_prev {
                format!(
                    "Previous preset restored, but couldn't save recovery snapshot for the new preset ({e})."
                )
            } else {
                format!("Couldn’t save previous settings. Nothing changed. ({e})")
            };
            self.last_degraded_reason = Some(msg.clone());
            return GameModeTransition::Failed(msg);
        }
        self.apply_scenario(sc, &mut snap, sysfs, dbus).await;
        let any_applied = self.last_apply_plan.as_ref().is_some_and(|p| {
            p.steps
                .iter()
                .any(|s| s.status == ScenarioFieldStatus::Applied)
        });
        if !any_applied {
            let _ = fs::remove_file(&self.snapshot_path);
            let msg = format!("No settings could be applied for preset '{}'.", sc.name);
            self.last_degraded_reason = Some(msg.clone());
            return GameModeTransition::Failed(msg);
        }
        let _ = save_recovery_snapshot(&self.snapshot_path, &snap);
        self.active = Some(snap);
        GameModeTransition::Activated(sc.id.clone())
    }

    /// Explicit user restore / handback: restores either a Manual preset or an active Game Mode session.
    pub async fn restore_manual_scenario(
        &mut self,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> GameModeTransition {
        if let Some(snap) = self.active.take() {
            let rep = self.apply_restore(&snap, sysfs, dbus).await;
            self.first_seen_game_ts = None;
            if let Err(detail) = self.persist_unresolved_or_remove(&snap, &rep, true) {
                return GameModeTransition::Failed(format!(
                    "Couldn't restore all settings ({detail}). Retryable snapshot kept."
                ));
            }
            return GameModeTransition::Restored(snap.scenario_id);
        }
        GameModeTransition::Unchanged
    }

    fn capture_snapshot(
        &self,
        sc: &PowerScenario,
        owner: ScenarioOwner,
        pid: Option<u32>,
        now_s: f64,
        sysfs: &SysfsBackend,
    ) -> ScenarioSnapshot {
        let prev_profile = sysfs.get_profile().ok();
        let prev_cpu_epp = sc.cpu_epp.as_ref().and_then(|_| sysfs.get_cpu_epp());
        let prev_turbo_boost = sc.turbo_boost.and_then(|_| sysfs.get_turbo_boost());
        let prev_kbd_brightness = sc
            .kbd_brightness
            .and_then(|_| sysfs.get_kbd_brightness().ok().map(|(l, _)| l));
        let prev_charge_limit = sc
            .charge_limit
            .and_then(|_| sysfs.get_battery_threshold().ok());
        let mut prev_ppt_limits = BTreeMap::new();
        if !sc.ppt_limits.is_empty() {
            if let Ok(lims) = sysfs.get_limits() {
                for k in sc.ppt_limits.keys() {
                    if let Some(found) = lims.iter().find(|l| &l.name == k) {
                        if let Some(cur) = found.current {
                            prev_ppt_limits.insert(k.clone(), cur);
                        }
                    }
                }
            }
        }
        ScenarioSnapshot {
            version: ScenarioSnapshot::VERSION,
            scenario_id: sc.id.clone(),
            source: owner.as_str().to_string(),
            owner: Some(owner),
            activated_ts: now_s.max(0.0) as u64,
            pid,
            prev_profile,
            prev_cpu_epp,
            prev_turbo_boost,
            prev_ppt_limits,
            prev_kbd_brightness,
            prev_charge_limit,
            ..Default::default()
        }
    }

    async fn write_profile_safe(
        &mut self,
        profile: Profile,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> bool {
        if !asusd_is_running(dbus).await && sysfs.set_profile(profile).is_ok() {
            return true;
        }
        if dbus.set_profile(profile).await.is_ok() {
            if sysfs.is_fake() {
                let _ = sysfs.set_profile(profile);
            }
            return true;
        }
        match sysfs.set_profile(profile) {
            Ok(()) => true,
            Err(e) => {
                if self.no_new_privs {
                    self.last_degraded_reason = Some(format!(
                        "NoNewPrivileges=yes prevents pkexec fallback ({e})"
                    ));
                }
                false
            }
        }
    }

    async fn write_charge_limit_safe(
        &self,
        limit: i64,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> std::result::Result<(), String> {
        if !asusd_is_running(dbus).await && sysfs.set_battery_threshold(limit).is_ok() {
            return Ok(());
        }
        let dbus_res = dbus.set_battery_threshold(limit).await;
        if dbus_res.is_ok() {
            if sysfs.is_fake() {
                let _ = sysfs.set_battery_threshold(limit);
            }
            return Ok(());
        }
        sysfs
            .set_battery_threshold(limit)
            .map_err(|e| e.to_string())
    }

    async fn apply_scenario(
        &mut self,
        sc: &PowerScenario,
        snap: &mut ScenarioSnapshot,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) {
        let caps = detect_scenario_capabilities(sysfs);
        let mut plan = build_scenario_plan(sc, &caps);

        if self.write_profile_safe(sc.profile, sysfs, dbus).await {
            snap.applied_profile = Some(sc.profile);
            plan.set_field_status("profile", ScenarioFieldStatus::Applied, None);
        } else {
            snap.prev_profile = None;
            plan.set_field_status(
                "profile",
                ScenarioFieldStatus::Failed,
                Some("failed to apply profile".into()),
            );
        }
        if let Some(ref epp) = sc.cpu_epp {
            if caps.cpu_epp {
                match sysfs.set_cpu_epp(epp) {
                    Ok(()) => {
                        snap.applied_cpu_epp = Some(epp.clone());
                        plan.set_field_status("cpu_epp", ScenarioFieldStatus::Applied, None);
                    }
                    Err(e) => {
                        snap.prev_cpu_epp = None;
                        plan.set_field_status(
                            "cpu_epp",
                            ScenarioFieldStatus::Failed,
                            Some(e.to_string()),
                        );
                    }
                }
            } else {
                snap.prev_cpu_epp = None;
                plan.set_field_status("cpu_epp", ScenarioFieldStatus::Unchanged, None);
            }
        }
        if let Some(boost) = sc.turbo_boost {
            if caps.turbo_boost {
                match sysfs.set_turbo_boost(boost) {
                    Ok(()) => {
                        snap.applied_turbo_boost = Some(boost);
                        plan.set_field_status("turbo_boost", ScenarioFieldStatus::Applied, None);
                    }
                    Err(e) => {
                        snap.prev_turbo_boost = None;
                        plan.set_field_status(
                            "turbo_boost",
                            ScenarioFieldStatus::Failed,
                            Some(e.to_string()),
                        );
                    }
                }
            } else {
                snap.prev_turbo_boost = None;
                plan.set_field_status("turbo_boost", ScenarioFieldStatus::Unchanged, None);
            }
        }
        if let Some(bri) = sc.kbd_brightness {
            if caps.kbd_brightness {
                match sysfs.set_kbd_brightness(bri) {
                    Ok(()) => {
                        snap.applied_kbd_brightness = Some(bri);
                        plan.set_field_status("kbd_brightness", ScenarioFieldStatus::Applied, None);
                    }
                    Err(e) => {
                        snap.prev_kbd_brightness = None;
                        plan.set_field_status(
                            "kbd_brightness",
                            ScenarioFieldStatus::Failed,
                            Some(e.to_string()),
                        );
                    }
                }
            } else {
                snap.prev_kbd_brightness = None;
            }
        }
        if let Some(lim) = sc.charge_limit {
            if caps.charge_limit {
                match self.write_charge_limit_safe(lim, sysfs, dbus).await {
                    Ok(()) => {
                        snap.applied_charge_limit = Some(lim);
                        plan.set_field_status("charge_limit", ScenarioFieldStatus::Applied, None);
                    }
                    Err(e) => {
                        snap.prev_charge_limit = None;
                        plan.set_field_status("charge_limit", ScenarioFieldStatus::Failed, Some(e));
                    }
                }
            } else {
                snap.prev_charge_limit = None;
            }
        }
        for (name, &val) in &sc.ppt_limits {
            let fkey = format!("ppt:{name}");
            if caps.available_ppt_limits.contains(name) {
                match sysfs.set_limit(name, val) {
                    Ok(()) => {
                        snap.applied_ppt_limits.insert(name.clone(), val);
                        plan.set_field_status(&fkey, ScenarioFieldStatus::Applied, None);
                    }
                    Err(e) => {
                        snap.prev_ppt_limits.remove(name);
                        plan.set_field_status(
                            &fkey,
                            ScenarioFieldStatus::Failed,
                            Some(e.to_string()),
                        );
                    }
                }
            } else {
                snap.prev_ppt_limits.remove(name);
            }
        }
        self.last_apply_plan = Some(plan);
    }

    async fn read_current_profile(
        &self,
        expected: Option<Profile>,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> Option<Profile> {
        let sys_p = sysfs.get_profile().ok();
        let dbus_p = dbus.get_profile().await.map(|(p, _)| p).ok();
        match (sys_p, dbus_p, expected) {
            (Some(sp), Some(dp), Some(exp)) if sysfs.is_fake() && sp == exp && dp != exp => {
                Some(dp)
            }
            (Some(sp), _, _) => Some(sp),
            (None, dp, _) => dp,
        }
    }

    async fn read_current_charge_limit(
        &self,
        expected: Option<i64>,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> Option<i64> {
        let sys_l = sysfs.get_battery_threshold().ok();
        let dbus_l = dbus.get_battery_threshold().await.ok();
        match (sys_l, dbus_l, expected) {
            (Some(sl), Some(dl), Some(exp)) if sysfs.is_fake() && sl == exp && dl != exp => {
                Some(dl)
            }
            (Some(sl), _, _) => Some(sl),
            (None, dl, _) => dl,
        }
    }

    async fn apply_restore(
        &mut self,
        snap: &ScenarioSnapshot,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> ScenarioRestoreReport {
        let mut rep = ScenarioRestoreReport {
            scenario_id: snap.scenario_id.clone(),
            ..Default::default()
        };

        if let Some(prev) = snap.prev_profile {
            let cur = self
                .read_current_profile(snap.applied_profile, sysfs, dbus)
                .await;
            if let (Some(exp), Some(obs)) = (snap.applied_profile, cur) {
                if obs != exp {
                    rep.conflicts.push(ScenarioFieldConflict {
                        field: "profile".into(),
                        previous: prev.as_str().into(),
                        expected_applied: exp.as_str().into(),
                        observed_current: obs.as_str().into(),
                    });
                } else if self.write_profile_safe(prev, sysfs, dbus).await {
                    rep.restored_fields.push("profile".into());
                } else {
                    rep.failed_fields
                        .push(("profile".into(), "failed to restore profile".into()));
                }
            } else if self.write_profile_safe(prev, sysfs, dbus).await {
                rep.restored_fields.push("profile".into());
            } else {
                rep.failed_fields
                    .push(("profile".into(), "failed to restore profile".into()));
            }
        }

        if let Some(ref prev_epp) = snap.prev_cpu_epp {
            let cur = sysfs.get_cpu_epp();
            if let (Some(ref exp), Some(obs)) = (&snap.applied_cpu_epp, cur) {
                if &obs != exp {
                    rep.conflicts.push(ScenarioFieldConflict {
                        field: "cpu_epp".into(),
                        previous: prev_epp.clone(),
                        expected_applied: exp.clone(),
                        observed_current: obs,
                    });
                } else if let Err(e) = sysfs.set_cpu_epp(prev_epp) {
                    rep.failed_fields.push(("cpu_epp".into(), e.to_string()));
                } else {
                    rep.restored_fields.push("cpu_epp".into());
                }
            } else if let Err(e) = sysfs.set_cpu_epp(prev_epp) {
                rep.failed_fields.push(("cpu_epp".into(), e.to_string()));
            } else {
                rep.restored_fields.push("cpu_epp".into());
            }
        }

        if let Some(prev_boost) = snap.prev_turbo_boost {
            let cur = sysfs.get_turbo_boost();
            if let (Some(exp), Some(obs)) = (snap.applied_turbo_boost, cur) {
                if obs != exp {
                    rep.conflicts.push(ScenarioFieldConflict {
                        field: "turbo_boost".into(),
                        previous: prev_boost.to_string(),
                        expected_applied: exp.to_string(),
                        observed_current: obs.to_string(),
                    });
                } else if let Err(e) = sysfs.set_turbo_boost(prev_boost) {
                    rep.failed_fields
                        .push(("turbo_boost".into(), e.to_string()));
                } else {
                    rep.restored_fields.push("turbo_boost".into());
                }
            } else if let Err(e) = sysfs.set_turbo_boost(prev_boost) {
                rep.failed_fields
                    .push(("turbo_boost".into(), e.to_string()));
            } else {
                rep.restored_fields.push("turbo_boost".into());
            }
        }

        if let Some(bri) = snap.prev_kbd_brightness {
            let cur = sysfs.get_kbd_brightness().ok().map(|(l, _)| l);
            if let (Some(exp), Some(obs)) = (snap.applied_kbd_brightness, cur) {
                if obs != exp {
                    rep.conflicts.push(ScenarioFieldConflict {
                        field: "kbd_brightness".into(),
                        previous: bri.to_string(),
                        expected_applied: exp.to_string(),
                        observed_current: obs.to_string(),
                    });
                } else if let Err(e) = sysfs.set_kbd_brightness(bri) {
                    rep.failed_fields
                        .push(("kbd_brightness".into(), e.to_string()));
                } else {
                    rep.restored_fields.push("kbd_brightness".into());
                }
            } else if let Err(e) = sysfs.set_kbd_brightness(bri) {
                rep.failed_fields
                    .push(("kbd_brightness".into(), e.to_string()));
            } else {
                rep.restored_fields.push("kbd_brightness".into());
            }
        }

        if let Some(lim) = snap.prev_charge_limit {
            let cur = self
                .read_current_charge_limit(snap.applied_charge_limit, sysfs, dbus)
                .await;
            if let (Some(exp), Some(obs)) = (snap.applied_charge_limit, cur) {
                if obs != exp {
                    rep.conflicts.push(ScenarioFieldConflict {
                        field: "charge_limit".into(),
                        previous: lim.to_string(),
                        expected_applied: exp.to_string(),
                        observed_current: obs.to_string(),
                    });
                } else if let Err(e) = self.write_charge_limit_safe(lim, sysfs, dbus).await {
                    rep.failed_fields.push(("charge_limit".into(), e));
                } else {
                    rep.restored_fields.push("charge_limit".into());
                }
            } else if let Err(e) = self.write_charge_limit_safe(lim, sysfs, dbus).await {
                rep.failed_fields.push(("charge_limit".into(), e));
            } else {
                rep.restored_fields.push("charge_limit".into());
            }
        }

        if !snap.prev_ppt_limits.is_empty() {
            let cur_lims: BTreeMap<String, i64> = sysfs
                .get_limits()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|l| l.current.map(|c| (l.name, c)))
                .collect();
            for (name, &val) in &snap.prev_ppt_limits {
                let fkey = format!("ppt:{name}");
                if let (Some(&exp), Some(&obs)) =
                    (snap.applied_ppt_limits.get(name), cur_lims.get(name))
                {
                    if obs != exp {
                        rep.conflicts.push(ScenarioFieldConflict {
                            field: fkey,
                            previous: val.to_string(),
                            expected_applied: exp.to_string(),
                            observed_current: obs.to_string(),
                        });
                        continue;
                    }
                }
                if let Err(e) = sysfs.set_limit(name, val) {
                    rep.failed_fields.push((fkey, e.to_string()));
                } else {
                    rep.restored_fields.push(fkey);
                }
            }
        }

        self.last_restore_report = Some(rep.clone());
        rep
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use asusius_core::scenarios::builtin_scenarios;
    use asusius_sys::dbus::MockDbusTransport;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    #[tokio::test]
    async fn unapplied_failed_cpu_fields_are_cleared_before_restore() {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let mk = |rel: &str, txt: &str| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, txt).unwrap();
            p
        };
        mk("sys/firmware/acpi/platform_profile", "performance\n");
        mk(
            "sys/firmware/acpi/platform_profile_choices",
            "quiet balanced performance\n",
        );
        mk(
            "sys/class/power_supply/BAT0/charge_control_end_threshold",
            "75\n",
        );
        mk("sys/class/leds/asus::kbd_backlight/brightness", "3\n");
        mk("sys/class/leds/asus::kbd_backlight/max_brightness", "3\n");
        let epp = mk(
            "sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference",
            "performance\n",
        );
        mk(
            "sys/devices/system/cpu/cpufreq/policy0/energy_performance_available_preferences",
            "performance power\n",
        );
        let turbo = mk("sys/devices/system/cpu/intel_pstate/no_turbo", "0\n");

        fs::set_permissions(&epp, fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(&turbo, fs::Permissions::from_mode(0o444)).unwrap();

        let sysfs = SysfsBackend::with_root(root);
        let dbus = MockDbusTransport::default();
        *dbus.profile.lock().unwrap() = Profile::Performance;
        *dbus.threshold.lock().unwrap() = 75;
        let state_dir = root.join("state");
        let snap_path = state_dir.join("active-scenario.json");
        let mut ctrl = GameModeController::new(&state_dir);

        let quiet_study = builtin_scenarios()
            .into_iter()
            .find(|s| s.id == "quiet-study")
            .unwrap();
        let tr = ctrl
            .apply_manual_scenario(&quiet_study, &sysfs, &dbus, 100.0)
            .await;
        assert_eq!(tr, GameModeTransition::Activated("quiet-study".into()));

        let persisted: ScenarioSnapshot =
            serde_json::from_str(&fs::read_to_string(&snap_path).unwrap()).unwrap();
        assert_eq!(persisted.prev_profile, Some(Profile::Performance));
        assert_eq!(persisted.applied_profile, Some(Profile::Quiet));
        assert_eq!(persisted.prev_cpu_epp, None);
        assert_eq!(persisted.applied_cpu_epp, None);
        assert_eq!(persisted.prev_turbo_boost, None);
        assert_eq!(persisted.applied_turbo_boost, None);
        assert_eq!(persisted.prev_kbd_brightness, Some(3));
        assert_eq!(persisted.applied_kbd_brightness, Some(1));
        assert_eq!(persisted.prev_charge_limit, Some(75));
        assert_eq!(persisted.applied_charge_limit, Some(80));

        let rst = ctrl.restore_manual_scenario(&sysfs, &dbus).await;
        assert_eq!(rst, GameModeTransition::Restored("quiet-study".into()));
        assert!(!snap_path.exists());
        assert_eq!(sysfs.get_profile().unwrap(), Profile::Performance);
        assert_eq!(sysfs.get_battery_threshold().unwrap(), 75);
        assert_eq!(sysfs.get_kbd_brightness().unwrap().0, 3);

        // Restore write bits so TempDir cleanup always succeeds.
        let _ = fs::set_permissions(&epp, fs::Permissions::from_mode(0o644));
        let _ = fs::set_permissions(&turbo, fs::Permissions::from_mode(0o644));
    }
}
