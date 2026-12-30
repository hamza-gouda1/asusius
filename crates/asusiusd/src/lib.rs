// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

pub mod analytics_sampler;
pub mod automation_engine;
pub mod game_mode;
pub mod ipc_server;
pub mod rgb;
pub mod scheduler;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use asusius_core::analytics::summarize_samples;
use asusius_core::automation::{parse_rules_from_values, AutomationRule};
use asusius_core::config::{
    clear_one_shot_charge_state, config_dir, load_hardware_state, load_one_shot_charge_state,
    runtime_dir, save_one_shot_charge_state, state_dir, update_hardware_state, write_json_atomic,
    AppConfig, EffectsConfig,
};
use asusius_core::ipc::{IpcEvent, IpcEventKind, IpcOp, IpcRequest, IpcResponse};
use asusius_core::models::Profile;
use asusius_core::scenarios::ScenarioOwner;
use asusius_sys::culprits::detect_dgpu_culprits_with;
use asusius_sys::dbus::{
    asusd_is_running, DbusTransport, MockDbusTransport, ReconnectingZbusTransport,
    UnavailableDbusTransport,
};
use asusius_sys::nvml::{DgpuStateMachine, DgpuStateOutput, NvmlProvider, NvmlSnapshot};
use asusius_sys::procs::{ProcEntry, ProcessWalker};
use asusius_sys::subproc::{local_minutes_of_day, local_weekday_and_minutes};
use asusius_sys::sysfs::{read_trimmed, write_via_helper_async, SysfsBackend};
use asusius_sys::updates_runner::{write_updates_cache, SystemUpdatesRunner, UpdatesReport};
use asusius_sys::upower::{upower_state_text, LocalVoltageStore, VoltageSample};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{watch, Mutex, Notify};

use crate::analytics_sampler::AnalyticsSampler;
use crate::automation_engine::{
    append_automation_log, dry_run_rule, evaluate_rules, AutomationEngine, LiveAutomationSink,
    WorldState,
};
use crate::game_mode::{GameModeController, GameModeTransition};
use crate::ipc_server::{bind_locked_ipc_socket, serve_client, IpcCommandHandler, SubscriberHub};
use crate::rgb::{effect_max_fps, is_animated_effect, EffectsStatus, RgbInputs, RgbRunner};
use crate::scheduler::UpdateScheduler;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: u32,
    pub version: String,
    pub profile: Option<String>,
    pub active_scenario: Option<String>,
    #[serde(default)]
    pub active_scenario_owner: Option<ScenarioOwner>,
    pub game_mode_active: bool,
    pub battery_threshold: Option<i64>,
    pub dgpu_active: bool,
    pub no_new_privs: bool,
    #[serde(default)]
    pub effects: EffectsStatus,
    #[serde(default)]
    pub active_rules: Vec<String>,
    #[serde(default)]
    pub automation_holders: BTreeMap<String, String>,
    pub updated_ts: f64,
}

impl DaemonStatus {
    pub fn with_effects(mut self, effects: EffectsStatus) -> Self {
        self.effects = effects;
        self
    }

    pub fn with_scenario_owner(mut self, owner: Option<ScenarioOwner>) -> Self {
        self.active_scenario_owner = owner;
        self
    }

    pub fn state_signature(&self) -> (bool, Option<&str>, Option<&str>, bool, Option<i64>, bool) {
        (
            self.running,
            self.profile.as_deref(),
            self.active_scenario.as_deref(),
            self.game_mode_active,
            self.battery_threshold,
            self.dgpu_active,
        )
    }
}

#[derive(PartialEq, Eq)]
struct StatusSig {
    running: bool,
    profile: Option<String>,
    active_scenario: Option<String>,
    active_scenario_owner: Option<ScenarioOwner>,
    game_mode_active: bool,
    battery_threshold: Option<i64>,
    dgpu_active: bool,
    effects_running: bool,
    effects_effect: Option<String>,
    effects_rgb: Option<String>,
    effects_error: Option<String>,
    effects_waiting: Option<String>,
    effects_override: bool,
    effects_backlight_off: bool,
    active_rules: Vec<String>,
    automation_holders: BTreeMap<String, String>,
}

fn status_sig(s: &DaemonStatus) -> StatusSig {
    StatusSig {
        running: s.running,
        profile: s.profile.clone(),
        active_scenario: s.active_scenario.clone(),
        active_scenario_owner: s.active_scenario_owner,
        game_mode_active: s.game_mode_active,
        battery_threshold: s.battery_threshold,
        dgpu_active: s.dgpu_active,
        effects_running: s.effects.running,
        effects_effect: s.effects.effect.clone(),
        effects_rgb: s.effects.rgb.clone(),
        effects_error: s.effects.error.clone(),
        effects_waiting: s.effects.waiting.clone(),
        effects_override: s.effects.is_override,
        effects_backlight_off: s.effects.backlight_off,
        active_rules: s.active_rules.clone(),
        automation_holders: s.automation_holders.clone(),
    }
}

fn only_rgb_changed(prev: &StatusSig, next: &StatusSig) -> bool {
    prev.running == next.running
        && prev.profile == next.profile
        && prev.active_scenario == next.active_scenario
        && prev.active_scenario_owner == next.active_scenario_owner
        && prev.game_mode_active == next.game_mode_active
        && prev.battery_threshold == next.battery_threshold
        && prev.dgpu_active == next.dgpu_active
        && prev.effects_running == next.effects_running
        && prev.effects_effect == next.effects_effect
        && prev.effects_error == next.effects_error
        && prev.effects_waiting == next.effects_waiting
        && prev.effects_override == next.effects_override
        && prev.effects_backlight_off == next.effects_backlight_off
        && prev.active_rules == next.active_rules
        && prev.automation_holders == next.automation_holders
        && prev.effects_rgb != next.effects_rgb
}

/// Transition-driven writer updating `status.json` immediately on change or after `heartbeat_s`.
pub struct StatusTracker {
    path: PathBuf,
    last_written_ts: f64,
    last_sig: Option<StatusSig>,
    heartbeat_s: f64,
}

impl StatusTracker {
    pub fn new(path: PathBuf, heartbeat_s: f64) -> Self {
        Self {
            path,
            last_written_ts: -1000.0,
            last_sig: None,
            heartbeat_s: heartbeat_s.max(1.0),
        }
    }

    pub fn maybe_write(&mut self, status: &DaemonStatus, force: bool) -> bool {
        let sig = status_sig(status);
        let due = (status.updated_ts - self.last_written_ts) >= self.heartbeat_s;
        let should_write = if force || due {
            true
        } else {
            match &self.last_sig {
                None => true,
                Some(prev) if prev == &sig => false,
                Some(prev) if only_rgb_changed(prev, &sig) => {
                    // Throttle animated RGB-only updates to >=1s while keeping profile/mode/error instant.
                    (status.updated_ts - self.last_written_ts) >= 1.0
                        || sig.effects_effect.as_deref() == Some("profile")
                        || sig.effects_effect.as_deref() == Some("accent")
                }
                Some(_) => true,
            }
        };
        if should_write && write_json_atomic(&self.path, status, false).is_ok() {
            self.last_sig = Some(sig);
            self.last_written_ts = status.updated_ts;
            return true;
        }
        false
    }
}

/// Metadata (`mtime`, `len`, `ino`, `ctime_nsec`) watcher for hot-reloading `config.json`.
pub struct ConfigWatcher {
    path: PathBuf,
    last_stat: (Option<SystemTime>, Option<u64>, Option<u64>, Option<i64>),
}

impl ConfigWatcher {
    pub fn new(path: PathBuf) -> Self {
        Self {
            last_stat: Self::stat(&path),
            path,
        }
    }

    fn stat(path: &Path) -> (Option<SystemTime>, Option<u64>, Option<u64>, Option<i64>) {
        use std::os::unix::fs::MetadataExt;
        match std::fs::metadata(path) {
            Ok(m) => (
                m.modified().ok(),
                Some(m.len()),
                Some(m.ino()),
                Some(m.ctime_nsec()),
            ),
            Err(_) => (None, None, None, None),
        }
    }

    pub fn poll_if_changed(&mut self, current: &AppConfig) -> Option<AppConfig> {
        let cur_stat = Self::stat(&self.path);
        if cur_stat == self.last_stat {
            return None;
        }
        self.last_stat = cur_stat;
        match AppConfig::load(Some(&self.path)) {
            Ok(loaded) => {
                if &loaded != current {
                    Some(loaded)
                } else {
                    None
                }
            }
            Err(e) => {
                eprintln!(
                    "asusiusd: ignoring invalid config reload at {}: {e}",
                    self.path.display()
                );
                None
            }
        }
    }
}

pub fn collect_status(
    sysfs: &SysfsBackend,
    active_scenario: Option<&str>,
    game_mode_active: bool,
    no_new_privs: bool,
    running: bool,
    now_s: f64,
) -> DaemonStatus {
    let dgpu_active = sysfs
        .display_devices()
        .into_iter()
        .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"))
        .and_then(|d| read_trimmed(&d.dir.join("power/runtime_status")))
        .map(|s| s == "active")
        .unwrap_or(false);

    DaemonStatus {
        running,
        pid: std::process::id(),
        version: VERSION.to_string(),
        profile: sysfs.get_profile().ok().map(|p| p.as_str().to_string()),
        active_scenario: active_scenario.map(ToString::to_string),
        active_scenario_owner: None,
        game_mode_active,
        battery_threshold: sysfs.get_battery_threshold().ok(),
        dgpu_active,
        no_new_privs,
        effects: EffectsStatus::default(),
        active_rules: Vec::new(),
        automation_holders: BTreeMap::new(),
        updated_ts: now_s,
    }
}

struct CpuTotalSampler {
    prev_total: u64,
    prev_idle: u64,
}

impl CpuTotalSampler {
    fn new() -> Self {
        Self {
            prev_total: 0,
            prev_idle: 0,
        }
    }

    fn sample(&mut self, root: &Path) -> Option<f64> {
        let raw = std::fs::read_to_string(root.join("proc/stat")).ok()?;
        let line = raw.lines().next()?;
        let nums: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|s| s.parse::<u64>().ok())
            .collect();
        if nums.len() < 4 {
            return None;
        }
        let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
        let total: u64 = nums.iter().sum();
        if self.prev_total == 0 {
            self.prev_total = total;
            self.prev_idle = idle;
            return Some(0.0);
        }
        let dt = total.saturating_sub(self.prev_total);
        let di = idle.saturating_sub(self.prev_idle);
        self.prev_total = total;
        self.prev_idle = idle;
        if dt == 0 {
            return Some(0.0);
        }
        Some(((dt.saturating_sub(di) as f64) / (dt as f64) * 100.0).clamp(0.0, 100.0))
    }
}

struct SnapNvml(Option<NvmlSnapshot>);

impl NvmlProvider for SnapNvml {
    fn query_active(&self, _pci_addr: &str) -> Option<NvmlSnapshot> {
        self.0.clone()
    }
}

pub struct DaemonRouter {
    pub sysfs: SysfsBackend,
    pub cfg_path: PathBuf,
    pub st_dir: PathBuf,
    pub hub: SubscriberHub,
    pub status: Arc<Mutex<DaemonStatus>>,
    pub cfg: Arc<Mutex<AppConfig>>,
    pub wake_notify: Arc<Notify>,
    pub dbus: Arc<dyn DbusTransport>,
    pub dgpu_sm: Arc<Mutex<DgpuStateMachine>>,
    pub gm: Arc<Mutex<GameModeController>>,
    pub auto_eng: Arc<Mutex<AutomationEngine>>,
    pub effect_override: Arc<std::sync::Mutex<Option<String>>>,
}

impl DaemonRouter {
    pub fn new(
        sysfs: SysfsBackend,
        cfg_path: PathBuf,
        st_dir: PathBuf,
        hub: SubscriberHub,
        status: Arc<Mutex<DaemonStatus>>,
        cfg: Arc<Mutex<AppConfig>>,
        wake_notify: Arc<Notify>,
    ) -> Self {
        let gm = GameModeController::new(&st_dir);
        let dgpu_sm = DgpuStateMachine::new_fd_free(!sysfs.is_fake());
        let dbus: Arc<dyn DbusTransport> = if sysfs.is_fake() {
            Arc::new(MockDbusTransport::default())
        } else {
            Arc::new(UnavailableDbusTransport::new(
                "system D-Bus unavailable in standalone router",
            ))
        };
        Self {
            sysfs,
            cfg_path,
            st_dir,
            hub,
            status,
            cfg,
            wake_notify,
            dbus,
            dgpu_sm: Arc::new(Mutex::new(dgpu_sm)),
            gm: Arc::new(Mutex::new(gm)),
            auto_eng: Arc::new(Mutex::new(AutomationEngine::default())),
            effect_override: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_runtime(
        sysfs: SysfsBackend,
        cfg_path: PathBuf,
        st_dir: PathBuf,
        hub: SubscriberHub,
        status: Arc<Mutex<DaemonStatus>>,
        cfg: Arc<Mutex<AppConfig>>,
        wake_notify: Arc<Notify>,
        dbus: Arc<dyn DbusTransport>,
        dgpu_sm: Arc<Mutex<DgpuStateMachine>>,
        gm: Arc<Mutex<GameModeController>>,
        auto_eng: Arc<Mutex<AutomationEngine>>,
        effect_override: Arc<std::sync::Mutex<Option<String>>>,
    ) -> Self {
        Self {
            sysfs,
            cfg_path,
            st_dir,
            hub,
            status,
            cfg,
            wake_notify,
            dbus,
            dgpu_sm,
            gm,
            auto_eng,
            effect_override,
        }
    }
}

fn extract_desktop_id_from_unit(unit: &str) -> Option<String> {
    let low = unit.trim().to_ascii_lowercase();
    let stem = low.strip_suffix(".scope")?;
    for prefix in ["app-flatpak-", "app-gnome-", "app-kde-", "app-"] {
        if let Some(rest) = stem.strip_prefix(prefix) {
            let trimmed = match rest.rsplit_once('-') {
                Some((head, _)) if head.contains('.') => head,
                _ => rest,
            };
            let clean = trimmed.strip_suffix(".desktop").unwrap_or(trimmed);
            if clean.contains('.') {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn collect_world_state(
    sysfs: &SysfsBackend,
    profile: Option<String>,
    procs: &[ProcEntry],
    now_s: f64,
) -> WorldState {
    let now_i = now_s as i64;
    let (weekday, local_minutes) = local_weekday_and_minutes(now_i);
    let mut apps = BTreeSet::new();
    let mut desktop_ids = BTreeSet::new();
    for p in procs {
        if p.kthread {
            continue;
        }
        let n = p.name.trim().to_ascii_lowercase();
        if !n.is_empty() {
            apps.insert(n);
        }
        if let Some(ref u) = p.unit {
            if let Some(id) = extract_desktop_id_from_unit(u) {
                desktop_ids.insert(id);
            }
        }
        if let Some(first) = p.cmdline.split_whitespace().next() {
            if let Some(base) = Path::new(first).file_name().and_then(|s| s.to_str()) {
                let b = base.trim().to_ascii_lowercase();
                if !b.is_empty() {
                    apps.insert(b);
                }
            }
        }
    }
    WorldState {
        now_unix_s: now_i,
        local_minutes,
        weekday,
        on_ac: sysfs.on_ac(),
        battery: sysfs.read_battery_snapshot().0,
        apps,
        desktop_ids,
        profile: profile.or_else(|| sysfs.get_profile().ok().map(|p| p.as_str().to_string())),
    }
}

fn build_display_auto_rules(cfg: &AppConfig) -> Vec<asusius_core::automation::AutomationRule> {
    use asusius_core::automation::{AutomationRule, RuleAction, RuleTrigger};
    use serde_json::{json, Map};

    if !cfg.display.enabled {
        return Vec::new();
    }
    let mk = |id: &str, name: &str, src: &str, hz: f64| {
        let mut params = Map::new();
        params.insert("value".into(), json!(hz));
        if let Some(ref conn) = cfg.display.connector {
            if !conn.trim().is_empty() {
                params.insert("connector".into(), json!(conn.trim()));
            }
        }
        AutomationRule {
            id: id.into(),
            name: name.into(),
            enabled: true,
            trigger: RuleTrigger::Power { source: src.into() },
            actions: vec![RuleAction {
                action_type: "refresh_rate".into(),
                params,
            }],
            priority: -50,
            debounce_s: 2,
            restore: true,
        }
    };
    let mut out = Vec::new();
    if let Some(ac_hz) = cfg.display.ac_hz {
        out.push(mk("__display-ac", "Auto refresh rate (AC)", "ac", ac_hz));
    }
    if let Some(bat_hz) = cfg.display.battery_hz {
        out.push(mk(
            "__display-battery",
            "Auto refresh rate (Battery)",
            "battery",
            bat_hz,
        ));
    }
    out
}

fn sync_automation_from_cfg(eng: &mut AutomationEngine, cfg: &AppConfig) {
    eng.set_dry_run(cfg.automation.dry_run);
    eng.sync_ppd = cfg.automation.sync_ppd;
    let mut rules = if cfg.automation.enabled {
        match parse_rules_from_values(&cfg.automation.rules) {
            Ok(rules) => rules,
            Err(e) => {
                eprintln!("asusiusd: ignoring invalid automation rules: {e}");
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    rules.extend(build_display_auto_rules(cfg));
    eng.set_rules(rules);
}

fn effective_effects(
    cfg: &EffectsConfig,
    ov: &std::sync::Mutex<Option<String>>,
) -> (EffectsConfig, bool) {
    let over = ov.lock().ok().and_then(|g| g.clone());
    if let Some(name) = over {
        let mut c = cfg.clone();
        c.active = Some(name);
        (c, true)
    } else {
        (cfg.clone(), false)
    }
}

impl IpcCommandHandler for DaemonRouter {
    fn handle_request<'a>(
        &'a self,
        req: IpcRequest,
    ) -> Pin<Box<dyn Future<Output = IpcResponse> + Send + 'a>> {
        Box::pin(async move {
            match req.op {
                IpcOp::Ping => IpcResponse::ok(req.id, json!({"pong": true, "version": VERSION})),
                IpcOp::Subscribe => IpcResponse::ok(req.id, json!({"subscribed": true})),
                IpcOp::Status => {
                    let st = self.status.lock().await.clone();
                    IpcResponse::ok(req.id, serde_json::to_value(st).unwrap_or_default())
                }
                IpcOp::SetProfile => {
                    let Some(name) = req.params.get("profile").and_then(|v| v.as_str()) else {
                        return IpcResponse::err(req.id, "invalid_params", "missing profile");
                    };
                    let Ok(prof) = Profile::parse(name) else {
                        return IpcResponse::err(
                            req.id,
                            "invalid_params",
                            format!("unknown profile {name:?}"),
                        );
                    };
                    let already_applied = req
                        .params
                        .get("already_applied")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let write_res =
                        if already_applied && self.sysfs.get_profile().ok() == Some(prof) {
                            Ok(())
                        } else if self.sysfs.is_fake() {
                            self.sysfs.set_profile(prof)
                        } else {
                            match self.dbus.set_profile(prof).await {
                                Ok(_) => Ok(()),
                                Err(_) => self.sysfs.set_profile(prof),
                            }
                        };
                    if let Err(e) = write_res {
                        return IpcResponse::err(req.id, "backend", e.to_string());
                    }
                    self.dbus.invalidate_kbd_cache().await;
                    let cleared_sc = self.gm.lock().await.reconcile_external_profile(Some(prof));
                    let _ = update_hardware_state(&self.st_dir, |st| {
                        st.profile = Some(prof);
                    });
                    {
                        let mut st = self.status.lock().await;
                        st.profile = Some(prof.as_str().to_string());
                        if cleared_sc.is_some() {
                            st.active_scenario = None;
                            st.active_scenario_owner = None;
                            st.game_mode_active = false;
                        }
                        st.updated_ts = now_unix_s();
                    }
                    self.wake_notify.notify_one();
                    if let Some(sc_id) = cleared_sc {
                        self.hub
                            .broadcast(&IpcEvent::new(
                                IpcEventKind::ScenarioChanged,
                                now_unix_s(),
                                json!({
                                    "active": false,
                                    "scenario": serde_json::Value::Null,
                                    "previous_scenario": sc_id,
                                    "reason": "profile_changed"
                                }),
                            ))
                            .await;
                    }
                    let ev = IpcEvent::new(
                        IpcEventKind::ProfileChanged,
                        now_unix_s(),
                        json!({"profile": prof.as_str()}),
                    );
                    self.hub.broadcast(&ev).await;
                    IpcResponse::ok(req.id, json!({"ok": true, "profile": prof.as_str()}))
                }
                IpcOp::ApplyScenario => {
                    let Some(id) = req.params.get("id").and_then(|v| v.as_str()) else {
                        return IpcResponse::err(req.id, "invalid_params", "missing scenario id");
                    };
                    let cfg = self.cfg.lock().await.clone();
                    let Some(sc) = cfg.all_scenarios().into_iter().find(|s| s.id == id) else {
                        return IpcResponse::err(
                            req.id,
                            "not_found",
                            format!("unknown scenario {id:?}"),
                        );
                    };
                    let now = now_unix_s();
                    let (tr, owner, plan) = {
                        let mut gm = self.gm.lock().await;
                        let tr = gm
                            .apply_manual_scenario(&sc, &self.sysfs, self.dbus.as_ref(), now)
                            .await;
                        (tr, gm.active_owner(), gm.last_apply_plan().cloned())
                    };
                    if let GameModeTransition::Failed(msg) = tr {
                        return IpcResponse::err(req.id, "snapshot_failed", msg);
                    }
                    let summary = plan.as_ref().map(|p| p.summary_line());
                    self.wake_notify.notify_one();
                    self.hub
                        .broadcast(&IpcEvent::new(
                            IpcEventKind::ProfileChanged,
                            now,
                            json!({"profile": sc.profile.as_str()}),
                        ))
                        .await;
                    let ev = IpcEvent::new(
                        IpcEventKind::ScenarioChanged,
                        now,
                        json!({
                            "active": true,
                            "scenario": sc.id,
                            "owner": owner,
                            "profile": sc.profile.as_str(),
                            "plan": plan,
                            "summary": summary
                        }),
                    );
                    self.hub.broadcast(&ev).await;
                    IpcResponse::ok(
                        req.id,
                        json!({
                            "ok": true,
                            "scenario": sc.id,
                            "owner": owner,
                            "profile": sc.profile.as_str(),
                            "plan": plan,
                            "summary": summary
                        }),
                    )
                }
                IpcOp::RestoreScenario => {
                    let now = now_unix_s();
                    let (tr, report) = {
                        let mut gm = self.gm.lock().await;
                        let tr = gm
                            .restore_manual_scenario(&self.sysfs, self.dbus.as_ref())
                            .await;
                        (tr, gm.last_restore_report().cloned())
                    };
                    let (restored, err_msg) = match tr {
                        GameModeTransition::Restored(id) => (Some(id), None),
                        GameModeTransition::Failed(msg) => (None, Some(msg)),
                        _ => (None, None),
                    };
                    let restored_fields = report
                        .as_ref()
                        .map(|r| r.restored_fields.clone())
                        .unwrap_or_default();
                    let conflicts = report
                        .as_ref()
                        .map(|r| r.conflicts.clone())
                        .unwrap_or_default();
                    let failed_fields = report
                        .as_ref()
                        .map(|r| r.failed_fields.clone())
                        .unwrap_or_default();
                    self.wake_notify.notify_one();
                    if let Some(msg) = err_msg {
                        self.hub
                            .broadcast(&IpcEvent::new(
                                IpcEventKind::ScenarioChanged,
                                now,
                                json!({
                                    "active": true,
                                    "restored": restored,
                                    "restored_fields": restored_fields,
                                    "conflicts": conflicts,
                                    "failed_fields": failed_fields,
                                    "error": msg,
                                }),
                            ))
                            .await;
                        return IpcResponse::err(req.id, "restore_failed", msg);
                    }
                    self.hub
                        .broadcast(&IpcEvent::new(
                            IpcEventKind::ScenarioChanged,
                            now,
                            json!({
                                "active": false,
                                "restored": restored,
                                "restored_fields": restored_fields,
                                "conflicts": conflicts,
                                "failed_fields": failed_fields,
                            }),
                        ))
                        .await;
                    IpcResponse::ok(
                        req.id,
                        json!({
                            "ok": true,
                            "restored": restored,
                            "restored_fields": restored_fields,
                            "conflicts": conflicts,
                            "failed_fields": failed_fields,
                        }),
                    )
                }
                IpcOp::DgpuSample => {
                    let now = now_unix_s();
                    let dev = self
                        .sysfs
                        .display_devices()
                        .into_iter()
                        .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"));
                    let out = match dev {
                        Some(d) => {
                            let mut sm = self.dgpu_sm.lock().await;
                            sm.sample(&d.dir, &d.addr, now)
                        }
                        None => DgpuStateOutput {
                            state_label: "absent".into(),
                            ..Default::default()
                        },
                    };
                    IpcResponse::ok(req.id, serde_json::to_value(out).unwrap_or_default())
                }
                IpcOp::GetCulprits => {
                    let now = now_unix_s();
                    let dev = self
                        .sysfs
                        .display_devices()
                        .into_iter()
                        .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"));
                    let snap = if let Some(d) = dev {
                        let mut sm = self.dgpu_sm.lock().await;
                        sm.sample(&d.dir, &d.addr, now).snapshot
                    } else {
                        None
                    };
                    let rep = detect_dgpu_culprits_with(&self.sysfs, &SnapNvml(snap));
                    IpcResponse::ok(req.id, serde_json::to_value(rep).unwrap_or_default())
                }
                IpcOp::AutomationDryRun => {
                    let now = now_unix_s();
                    let cur_cfg = self.cfg.lock().await.clone();
                    let st_prof = self.status.lock().await.profile.clone();
                    let mut walker = ProcessWalker::new();
                    let procs = walker.walk(self.sysfs.root(), now);
                    let world = collect_world_state(&self.sysfs, st_prof, &procs, now);
                    let rules = match parse_rules_from_values(&cur_cfg.automation.rules) {
                        Ok(r) => r,
                        Err(e) => return IpcResponse::err(req.id, "config_error", e.to_string()),
                    };
                    let mut eval = evaluate_rules(&rules, &world);
                    if let Some(rule_val) = req.params.get("rule") {
                        match AutomationRule::from_value(rule_val, 0) {
                            Ok(single) => {
                                let updated_kbd = Arc::new(std::sync::Mutex::new(None));
                                let sink = LiveAutomationSink {
                                    sysfs: &self.sysfs,
                                    dbus: self.dbus.as_ref(),
                                    effect_override: &self.effect_override,
                                    saved_kbd_under_fx: None,
                                    updated_kbd,
                                    wake_notify: None,
                                    fake_display: None,
                                    display_bus: None,
                                };
                                let actions = dry_run_rule(&single, &sink).await;
                                if let Some(obj) = eval.as_object_mut() {
                                    obj.insert("actions".into(), serde_json::Value::Array(actions));
                                }
                            }
                            Err(e) => {
                                return IpcResponse::err(req.id, "invalid_params", e.to_string());
                            }
                        }
                    }
                    IpcResponse::ok(req.id, eval)
                }
                IpcOp::GetAnalytics => {
                    let store = asusius_core::analytics::AnalyticsStore::new(
                        self.st_dir.join("power_analytics.jsonl"),
                    );
                    let rows = store.read_since(None, 2000).unwrap_or_default();
                    let summary = summarize_samples(&rows, None, None);
                    IpcResponse::ok(req.id, serde_json::to_value(summary).unwrap_or_default())
                }
                IpcOp::Reload => match AppConfig::load(Some(&self.cfg_path)) {
                    Ok(loaded) => {
                        {
                            let mut eng = self.auto_eng.lock().await;
                            sync_automation_from_cfg(&mut eng, &loaded);
                        }
                        *self.cfg.lock().await = loaded;
                        self.wake_notify.notify_one();
                        IpcResponse::ok(req.id, json!({"reloaded": true}))
                    }
                    Err(e) => IpcResponse::err(req.id, "config_error", e.to_string()),
                },
            }
        })
    }
}

pub fn rgb_timer_interval(eff_cfg: &EffectsConfig, flash_needs_step: bool) -> Option<Duration> {
    if flash_needs_step {
        let flash_fps = 20.0_f64.min((eff_cfg.fps.clamp(1, 60)) as f64).max(1.0);
        let ms = (1000.0 / flash_fps).round().clamp(16.0, 1000.0) as u64;
        Some(Duration::from_millis(ms))
    } else if is_animated_effect(eff_cfg) {
        let ms = (1000.0 / effect_max_fps(eff_cfg))
            .round()
            .clamp(16.0, 1000.0) as u64;
        Some(Duration::from_millis(ms))
    } else {
        None
    }
}

pub fn idle_house_interval(cfg: &AppConfig, eng: &AutomationEngine) -> Duration {
    let has_enabled_rules =
        (cfg.automation.enabled || cfg.display.enabled) && eng.rules().iter().any(|r| r.enabled);
    if cfg.game_mode.enabled
        || has_enabled_rules
        || cfg.kbd_idle.enabled
        || cfg.kbd_idle.ac_brightness.is_some()
        || cfg.kbd_idle.battery_brightness.is_some()
    {
        Duration::from_secs(1)
    } else {
        Duration::from_secs(10)
    }
}

pub fn should_wake_on_props_changed<'a, I>(iface: &str, changed_keys: I) -> bool
where
    I: IntoIterator<Item = &'a str>,
{
    match iface {
        "xyz.ljones.Platform" => changed_keys
            .into_iter()
            .any(|k| matches!(k, "PlatformProfile" | "ChargeControlEndThreshold")),
        "org.freedesktop.UPower" => changed_keys.into_iter().any(|k| k == "OnBattery"),
        "org.freedesktop.UPower.PowerProfiles" | "net.hadess.PowerProfiles" => {
            changed_keys.into_iter().any(|k| k == "ActiveProfile")
        }
        "xyz.ljones.Aura" => changed_keys.into_iter().any(|k| k == "Brightness"),
        _ => false,
    }
}

#[derive(Debug, Default)]
pub struct KbdIdleController {
    dimmed: bool,
    saved_brightness: Option<u32>,
    last_on_ac: Option<bool>,
    last_known_brightness: Option<u32>,
}

async fn write_kbd_brightness(
    lvl: u32,
    asusd_on: bool,
    sysfs: &SysfsBackend,
    dbus: &dyn DbusTransport,
) -> bool {
    (!asusd_on && sysfs.set_kbd_brightness(lvl).is_ok())
        || dbus.set_kbd_brightness(lvl).await.is_ok()
        || (asusd_on && sysfs.set_kbd_brightness(lvl).is_ok())
        || (sysfs.is_hid_aura_writable() && sysfs.set_kbd_brightness_hid(lvl).is_ok())
}

pub fn screensaver_idle_to_ms(raw: u32, xdg_current_desktop: Option<&str>) -> u64 {
    let is_kde = xdg_current_desktop
        .map(|d| d.to_ascii_lowercase().contains("kde"))
        .unwrap_or(false);
    if is_kde {
        u64::from(raw)
    } else {
        u64::from(raw).saturating_mul(1000)
    }
}

impl KbdIdleController {
    pub fn on_resume(&mut self) {
        self.dimmed = false;
        self.saved_brightness = None;
        self.last_on_ac = None;
        self.last_known_brightness = None;
    }

    pub async fn step_with_idle_ms(
        &mut self,
        cfg: &asusius_core::config::KbdIdleConfig,
        on_ac: Option<bool>,
        idle_ms: Option<u64>,
        sysfs: &SysfsBackend,
        dbus: &dyn DbusTransport,
    ) -> bool {
        let mut wrote = false;
        let asusd_on = asusd_is_running(dbus).await;

        if let (Some(ac), Some(prev)) = (on_ac, self.last_on_ac) {
            if prev != ac {
                let target = if ac {
                    cfg.ac_brightness
                } else {
                    cfg.battery_brightness
                };
                if let Some(lvl) = target {
                    if self.dimmed {
                        self.saved_brightness = Some(lvl);
                    } else if write_kbd_brightness(lvl, asusd_on, sysfs, dbus).await {
                        self.last_known_brightness = Some(lvl);
                        wrote = true;
                    }
                }
            }
        }
        if on_ac.is_some() {
            self.last_on_ac = on_ac;
        }

        let timeout_s = if !cfg.enabled {
            0
        } else {
            match on_ac {
                Some(false) => cfg.battery_timeout_s,
                Some(true) | None => cfg.ac_timeout_s,
            }
        };

        let hid_writable = sysfs.is_hid_aura_writable();

        if timeout_s == 0 {
            if self.dimmed {
                if let Some(saved) = self.saved_brightness.take() {
                    let cur = if let Ok((lvl, _)) = sysfs.get_kbd_brightness() {
                        Some(lvl)
                    } else if asusd_on {
                        dbus.get_kbd_brightness().await.ok().map(|(lvl, _)| lvl)
                    } else {
                        None
                    };
                    if (cur == Some(0) || (cur.is_none() && hid_writable))
                        && write_kbd_brightness(saved, asusd_on, sysfs, dbus).await
                    {
                        self.last_known_brightness = Some(saved);
                        wrote = true;
                    }
                }
                self.dimmed = false;
            }
            return wrote;
        }

        let Some(idle) = idle_ms else {
            return wrote;
        };
        let threshold_ms = u64::from(timeout_s) * 1000;
        let cur = if let Ok((lvl, _)) = sysfs.get_kbd_brightness() {
            Some(lvl)
        } else if asusd_on {
            dbus.get_kbd_brightness().await.ok().map(|(lvl, _)| lvl)
        } else {
            None
        };
        if let Some(lvl) = cur.filter(|&l| l > 0) {
            self.last_known_brightness = Some(lvl);
        }

        if idle >= threshold_ms {
            if !self.dimmed {
                let target_save = match cur {
                    Some(lvl) if lvl > 0 => Some(lvl),
                    None if hid_writable => {
                        let fallback = self
                            .last_known_brightness
                            .or_else(|| {
                                if on_ac == Some(false) {
                                    cfg.battery_brightness
                                } else {
                                    cfg.ac_brightness
                                }
                            })
                            .unwrap_or(3);
                        (fallback > 0).then_some(fallback)
                    }
                    _ => None,
                };
                if let Some(save_lvl) = target_save {
                    if write_kbd_brightness(0, asusd_on, sysfs, dbus).await {
                        self.saved_brightness = Some(save_lvl);
                        self.dimmed = true;
                        wrote = true;
                    }
                }
            }
        } else if self.dimmed {
            if let Some(saved) = self.saved_brightness.take() {
                // Only restore if still dimmed at 0 (or unreadable on hidraw-only hardware)
                // so manual edits made while idle are preserved.
                if (cur == Some(0) || (cur.is_none() && hid_writable))
                    && write_kbd_brightness(saved, asusd_on, sysfs, dbus).await
                {
                    self.last_known_brightness = Some(saved);
                    wrote = true;
                }
            }
            self.dimmed = false;
        }
        wrote
    }
}

async fn query_session_idle_ms(
    session_conn: &mut Option<zbus::Connection>,
    backoff_until: &mut Option<std::time::Instant>,
) -> Option<u64> {
    if let Some(until) = *backoff_until {
        if std::time::Instant::now() < until {
            return None;
        }
        *backoff_until = None;
    }
    if session_conn.is_none() {
        match zbus::Connection::session().await {
            Ok(c) => *session_conn = Some(c),
            Err(_) => {
                *backoff_until = Some(std::time::Instant::now() + Duration::from_secs(60));
                return None;
            }
        }
    }
    let conn = session_conn.as_ref()?;
    let mut conn_broken = false;

    if let Ok(proxy) = zbus::proxy::Builder::<zbus::Proxy>::new(conn)
        .destination("org.gnome.Mutter.IdleMonitor")
        .path("/org/gnome/Mutter/IdleMonitor/Core")
        .interface("org.gnome.Mutter.IdleMonitor")
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
    {
        match proxy.call::<_, _, u64>("GetIdletime", &()).await {
            Ok(ms) => return Some(ms),
            Err(zbus::Error::MethodError(..)) => {}
            Err(_) => conn_broken = true,
        }
    }

    if !conn_broken {
        if let Ok(ss_proxy) = zbus::proxy::Builder::<zbus::Proxy>::new(conn)
            .destination("org.freedesktop.ScreenSaver")
            .path("/org/freedesktop/ScreenSaver")
            .interface("org.freedesktop.ScreenSaver")
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
        {
            match ss_proxy.call::<_, _, u32>("GetSessionIdleTime", &()).await {
                Ok(raw) => {
                    let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
                    return Some(screensaver_idle_to_ms(raw, desktop.as_deref()));
                }
                Err(zbus::Error::MethodError(..)) => {}
                Err(_) => conn_broken = true,
            }
        }
    }

    if conn_broken {
        *session_conn = None;
    }
    *backoff_until = Some(std::time::Instant::now() + Duration::from_secs(60));
    None
}

pub fn now_unix_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub async fn run_daemon(
    sysfs: SysfsBackend,
    cfg_path: &Path,
    rt_dir: &Path,
    st_dir: &Path,
    shutdown_rx: Option<watch::Receiver<bool>>,
) -> asusius_core::Result<()> {
    let lock_path = rt_dir.join("daemon.lock");
    let sock_path = rt_dir.join("ipc.sock");
    let status_path = rt_dir.join("status.json");

    let (_lock_file, listener) = bind_locked_ipc_socket(rt_dir, &lock_path, &sock_path)?;

    let init_cfg = match AppConfig::load(Some(cfg_path)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("asusiusd: initial config load failed ({e}); using defaults");
            AppConfig::default()
        }
    };
    let cfg = Arc::new(Mutex::new(init_cfg.clone()));
    let mut cfg_watcher = ConfigWatcher::new(cfg_path.to_path_buf());
    let hub = SubscriberHub::new();
    let wake_notify = Arc::new(Notify::new());

    let dbus: Arc<dyn DbusTransport> = if sysfs.is_fake() {
        Arc::new(MockDbusTransport::default())
    } else {
        Arc::new(ReconnectingZbusTransport::connect_or_lazy().await)
    };

    let mut init_gm = GameModeController::new(st_dir);
    let _ = init_gm.recover_on_startup(&sysfs, dbus.as_ref()).await;
    let init_gm_active = init_gm.is_game_mode_active();
    let init_gm_sc = init_gm.active_scenario_id().map(ToString::to_string);
    let init_gm_owner = init_gm.active_owner();
    let no_new_privs = init_gm.no_new_privs;
    let gm = Arc::new(Mutex::new(init_gm));

    let mut init_auto =
        AutomationEngine::new(init_cfg.automation.dry_run, init_cfg.automation.sync_ppd);
    sync_automation_from_cfg(&mut init_auto, &init_cfg);
    let auto_eng = Arc::new(Mutex::new(init_auto));

    let dgpu_sm = Arc::new(Mutex::new(DgpuStateMachine::new_fd_free(!sysfs.is_fake())));
    let effect_override = Arc::new(std::sync::Mutex::new(None::<String>));

    let mut rgb = RgbRunner::new_with_wake(st_dir, Some(wake_notify.clone()));
    let _ = rgb.recover_if_dirty(dbus.as_ref()).await;
    let boot_restore =
        restore_saved_hardware_state(st_dir, &sysfs, dbus.as_ref(), no_new_privs, None, false)
            .await;
    if !boot_restore.deferred_privilege.is_empty() {
        eprintln!(
            "asusiusd: {} saved sysfs setting(s) require privileged asusius-helper (apply from GUI/CLI or configure helper)",
            boot_restore.deferred_privilege.len()
        );
    }
    for warn in standalone_battery_restore_warnings(st_dir, sysfs.root(), &boot_restore) {
        eprintln!("asusiusd: [warn] {warn}");
    }
    if !boot_restore.errors.is_empty() {
        eprintln!(
            "asusiusd: hardware restore notes: {}",
            boot_restore.errors.join("; ")
        );
    }
    if step_one_shot_charge(st_dir, &sysfs, dbus.as_ref(), now_unix_s() as i64, true)
        .await
        .is_some()
    {
        wake_notify.notify_one();
    }

    let mut analytics = AnalyticsSampler::new(st_dir);
    let mut scheduler = UpdateScheduler::load(st_dir);
    let mut tracker = StatusTracker::new(status_path, 30.0);
    let mut walker = ProcessWalker::new();
    let mut walker_was_active = false;
    let mut cpu_sampler = CpuTotalSampler::new();
    let allow_subproc = !sysfs.is_fake();
    let fake_display = sysfs
        .is_fake()
        .then(asusius_sys::display::FakeDisplayConfig::default);
    let display_bus = asusius_sys::dbus::new_shared_bus();
    let updates_busy = Arc::new(AtomicBool::new(false));
    let mut kbd_idle = KbdIdleController::default();
    let mut session_bus: Option<zbus::Connection> = None;
    let mut idle_backoff_until: Option<std::time::Instant> = None;
    let mut last_auto_poll_mono = -1000.0_f64;
    let mut last_metered_skip_mono: Option<f64> = None;
    let mut last_volt_ts = -1000.0_f64;
    let mono_start = std::time::Instant::now();

    let init_status = collect_status(
        &sysfs,
        init_gm_sc.as_deref(),
        init_gm_active,
        no_new_privs,
        true,
        now_unix_s(),
    )
    .with_scenario_owner(init_gm_owner)
    .with_effects(rgb.status().clone());
    tracker.maybe_write(&init_status, true);
    let shared_status = Arc::new(Mutex::new(init_status));

    let router: Arc<dyn IpcCommandHandler> = Arc::new(DaemonRouter::with_runtime(
        sysfs.clone(),
        cfg_path.to_path_buf(),
        st_dir.to_path_buf(),
        hub.clone(),
        shared_status.clone(),
        cfg.clone(),
        wake_notify.clone(),
        dbus.clone(),
        dgpu_sm.clone(),
        gm.clone(),
        auto_eng.clone(),
        effect_override.clone(),
    ));

    let accept_hub = hub.clone();
    let accept_router = router.clone();
    let accept_sem = Arc::new(tokio::sync::Semaphore::new(64));
    let accept_task = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let Ok(permit) = accept_sem.clone().try_acquire_owned() else {
                        drop(stream);
                        continue;
                    };
                    let h = accept_hub.clone();
                    let r = accept_router.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        serve_client(stream, h, r).await;
                    });
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    });

    let (sleep_tx, mut sleep_rx) = tokio::sync::mpsc::channel::<bool>(4);
    let wake_for_bus = wake_notify.clone();
    let sys_signal_task = if !sysfs.is_fake() {
        Some(tokio::spawn(async move {
            use futures_util::StreamExt;
            let Ok(conn) = zbus::Connection::system().await else {
                return;
            };
            if let Ok(dbus_proxy) = zbus::Proxy::new(
                &conn,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
            )
            .await
            {
                for rule in [
                    "type='signal',interface='org.freedesktop.login1.Manager',member='PrepareForSleep'",
                    "type='signal',path='/xyz/ljones',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
                    "type='signal',path='/org/freedesktop/UPower',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
                    "type='signal',path='/org/freedesktop/UPower/PowerProfiles',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
                    "type='signal',path='/net/hadess/PowerProfiles',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
                    "type='signal',path_namespace='/xyz/ljones/aura',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged'",
                ] {
                    let _ = dbus_proxy.call::<_, _, ()>("AddMatch", &(rule,)).await;
                }
            }
            let mut stream = zbus::MessageStream::from(&conn);
            while let Some(Ok(msg)) = stream.next().await {
                match msg.header().member().map(|m| m.as_str()) {
                    Some("PrepareForSleep") => {
                        if let Ok(going) = msg.body().deserialize::<bool>() {
                            if sleep_tx.send(going).await.is_err() {
                                break;
                            }
                        }
                    }
                    Some("PropertiesChanged") => {
                        type PropsChangedBody = (
                            String,
                            std::collections::HashMap<String, zbus::OwnedVariant>,
                            Vec<String>,
                        );
                        if let Ok((iface, changed, invalidated)) =
                            msg.body().deserialize::<PropsChangedBody>()
                        {
                            if should_wake_on_props_changed(
                                &iface,
                                changed.keys().map(String::as_str),
                            ) || should_wake_on_props_changed(
                                &iface,
                                invalidated.iter().map(String::as_str),
                            ) {
                                wake_for_bus.notify_one();
                            }
                        }
                    }
                    _ => {}
                }
            }
        }))
    } else {
        None
    };

    let evdev_gesture_task = if !sysfs.is_fake() {
        let evdev_hub = hub.clone();
        let (g_tx, mut g_rx) =
            tokio::sync::mpsc::channel::<asusius_sys::touchpad_evdev::EvdevGesture>(16);
        let reader = tokio::spawn(asusius_sys::touchpad_evdev::run_touchpad_observer(
            move |g| {
                let _ = g_tx.try_send(g);
            },
        ));
        let forwarder = tokio::spawn(async move {
            while let Some(g) = g_rx.recv().await {
                evdev_hub
                    .broadcast(&IpcEvent::new(
                        IpcEventKind::TouchpadGesture,
                        now_unix_s(),
                        json!({"gesture": g.as_str(), "fingers": g.fingers()}),
                    ))
                    .await;
            }
        });
        Some((reader, forwarder))
    } else {
        None
    };

    let prof_watch_stop = Arc::new(AtomicBool::new(false));
    let prof_watch_handle = if !sysfs.is_fake() {
        let prof_path = sysfs.profile_path();
        let wake_prof = wake_notify.clone();
        let stop_flag = prof_watch_stop.clone();
        std::thread::Builder::new()
            .name("asusius-prof".into())
            .spawn(move || {
                use rustix::event::{poll, PollFd, PollFlags, Timespec};
                use std::io::{Read, Seek, SeekFrom};
                let Ok(mut file) = std::fs::File::open(&prof_path) else {
                    return;
                };
                // Linux kernfs keeps POLLPRI asserted until seek(0)+read() runs on the same FD.
                let read_fd = |f: &mut std::fs::File| -> Option<String> {
                    f.seek(SeekFrom::Start(0)).ok()?;
                    let mut buf = [0u8; 64];
                    let n = f.read(&mut buf).ok()?;
                    Some(String::from_utf8_lossy(&buf[..n]).trim().to_string())
                };
                let mut last_seen = read_fd(&mut file);
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: 500_000_000,
                };
                let mut err_streak: u32 = 0;
                while !stop_flag.load(Ordering::Relaxed) {
                    let mut fds = [PollFd::new(&file, PollFlags::PRI)];
                    match poll(&mut fds, Some(&timeout)) {
                        Ok(0) => {
                            err_streak = 0;
                        }
                        Ok(_) => {
                            let revents = fds[0].revents();
                            if revents.contains(PollFlags::PRI) {
                                err_streak = 0;
                                let cur = read_fd(&mut file);
                                if cur != last_seen {
                                    last_seen = cur;
                                    wake_prof.notify_one();
                                }
                            } else if revents.intersects(PollFlags::ERR | PollFlags::NVAL) {
                                break;
                            } else {
                                err_streak = err_streak.saturating_add(1);
                                if err_streak >= 3 {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        }
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(_) => break,
                    }
                }
            })
            .ok()
    } else {
        None
    };

    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigint = signal(SignalKind::interrupt()).ok();
    let mut sighup = signal(SignalKind::hangup()).ok();
    let mut ext_rx = shutdown_rx;
    let mut sleep_closed = false;
    let mut next_house_at = tokio::time::Instant::now() + Duration::from_secs(1);
    let mut last_fx_status = rgb.status().clone();
    let mut last_dgpu_active = shared_status.lock().await.dgpu_active;
    let mut last_profile: Option<String> = shared_status.lock().await.profile.clone();
    let mut prev_cfg_snapshot = cfg.lock().await.clone();
    let mut last_rgb_profile: Option<String> = None;
    let mut last_rgb_cfg: Option<EffectsConfig> = None;
    let mut last_on_ac: Option<bool> = sysfs.on_ac();
    wake_notify.notify_one();

    loop {
        let rgb_active = {
            let g = cfg.lock().await;
            let (eff_cfg, _) = effective_effects(&g.effects, &effect_override);
            rgb_timer_interval(&eff_cfg, rgb.needs_flash_step(now_unix_s()))
        };
        let house_cadence = {
            let g = cfg.lock().await;
            let eng = auto_eng.lock().await;
            idle_house_interval(&g, &eng)
        };

        tokio::select! {
            res = sleep_rx.recv(), if !sleep_closed => {
                let Some(going) = res else {
                    sleep_closed = true;
                    continue;
                };
                if going {
                    let tr = gm.lock().await.handle_prepare_for_sleep(true, &sysfs, dbus.as_ref()).await;
                    if matches!(tr, GameModeTransition::Restored(_)) {
                        hub.broadcast(&IpcEvent::new(
                            IpcEventKind::ScenarioChanged,
                            now_unix_s(),
                            json!({"active": false, "reason": "prepare_for_sleep"}),
                        )).await;
                    }
                } else {
                    rgb.invalidate_cache();
                    kbd_idle.on_resume();
                    let resume_restore = restore_saved_hardware_state(
                        st_dir,
                        &sysfs,
                        dbus.as_ref(),
                        no_new_privs,
                        None,
                        false,
                    )
                    .await;
                    for warn in standalone_battery_restore_warnings(
                        st_dir,
                        sysfs.root(),
                        &resume_restore,
                    ) {
                        eprintln!("asusiusd: [warn] {warn}");
                    }
                    if !resume_restore.errors.is_empty() {
                        eprintln!(
                            "asusiusd: resume hardware restore notes: {}",
                            resume_restore.errors.join("; ")
                        );
                    }
                    let _ = step_one_shot_charge(
                        st_dir,
                        &sysfs,
                        dbus.as_ref(),
                        now_unix_s() as i64,
                        true,
                    )
                    .await;
                    wake_notify.notify_one();
                }
            }
            _ = async {
                if let Some(s) = &mut sighup {
                    s.recv().await
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => {
                let prev = cfg.lock().await.clone();
                if let Ok(loaded) = AppConfig::load(Some(cfg_path)) {
                    prev_cfg_snapshot = loaded.clone();
                    sync_automation_from_cfg(&mut *auto_eng.lock().await, &loaded);
                    *cfg.lock().await = loaded.clone();
                    let _ = cfg_watcher.poll_if_changed(&loaded);
                } else if let Some(reloaded) = cfg_watcher.poll_if_changed(&prev) {
                    prev_cfg_snapshot = reloaded.clone();
                    sync_automation_from_cfg(&mut *auto_eng.lock().await, &reloaded);
                    *cfg.lock().await = reloaded;
                }
                rgb.invalidate_cache();
                wake_notify.notify_one();
            }
            _ = wake_notify.notified() => {
                let now = now_unix_s();
                let cur_cfg = cfg.lock().await.clone();
                if cur_cfg.effects != prev_cfg_snapshot.effects {
                    prev_cfg_snapshot = cur_cfg.clone();
                    rgb.invalidate_cache();
                }
                let (gm_active, gm_sc, gm_owner) = {
                    let g = gm.lock().await;
                    (
                        g.is_game_mode_active(),
                        g.active_scenario_id().map(ToString::to_string),
                        g.active_owner(),
                    )
                };
                let (active_rules, automation_holders) = {
                    let eng = auto_eng.lock().await;
                    (eng.active_ids(), eng.holders())
                };
                let mut cur_st = collect_status(
                    &sysfs,
                    gm_sc.as_deref(),
                    gm_active,
                    no_new_privs,
                    true,
                    now,
                )
                .with_scenario_owner(gm_owner);
                cur_st.active_rules = active_rules;
                cur_st.automation_holders = automation_holders;
                if cur_cfg.kbd_idle.enabled
                    || cur_cfg.kbd_idle.ac_brightness.is_some()
                    || cur_cfg.kbd_idle.battery_brightness.is_some()
                    || kbd_idle.dimmed
                {
                    let idle_ms = if cur_cfg.kbd_idle.enabled {
                        query_session_idle_ms(&mut session_bus, &mut idle_backoff_until).await
                    } else {
                        None
                    };
                    if kbd_idle
                        .step_with_idle_ms(
                            &cur_cfg.kbd_idle,
                            sysfs.on_ac(),
                            idle_ms,
                            &sysfs,
                            dbus.as_ref(),
                        )
                        .await
                    {
                        rgb.refresh_brightness_next_tick();
                    }
                }

                if cur_st.profile != last_profile {
                    last_profile = cur_st.profile.clone();
                    rgb.invalidate_cache();
                    dbus.invalidate_kbd_cache().await;
                    let parsed_prof = cur_st
                        .profile
                        .as_deref()
                        .and_then(|s| Profile::parse(s).ok());
                    let cleared_sc = gm.lock().await.reconcile_external_profile(parsed_prof);
                    if let Some(sc_id) = cleared_sc {
                        cur_st.active_scenario = None;
                        cur_st.active_scenario_owner = None;
                        cur_st.game_mode_active = false;
                        hub.broadcast(&IpcEvent::new(
                            IpcEventKind::ScenarioChanged,
                            now,
                            json!({
                                "active": false,
                                "scenario": serde_json::Value::Null,
                                "previous_scenario": sc_id,
                                "reason": "external_profile_change"
                            }),
                        ))
                        .await;
                    }
                    if let Some(ref p_str) = cur_st.profile {
                        hub.broadcast(&IpcEvent::new(
                            IpcEventKind::ProfileChanged,
                            now,
                            json!({"profile": p_str}),
                        ))
                        .await;
                    }
                }
                let cur_on_ac = sysfs.on_ac();
                if cur_on_ac != last_on_ac {
                    last_on_ac = cur_on_ac;
                    rgb.invalidate_cache();
                    dbus.invalidate_kbd_cache().await;
                }
                if let Some(restored_lim) =
                    step_one_shot_charge(st_dir, &sysfs, dbus.as_ref(), now as i64, false).await
                {
                    cur_st.battery_threshold = Some(restored_lim);
                }

                let (eff_cfg, is_ov) = effective_effects(&cur_cfg.effects, &effect_override);
                let inputs = collect_rgb_inputs(&sysfs, dbus.as_ref(), &eff_cfg, &cur_st, now, &mut cpu_sampler, &dgpu_sm).await;
                let _ = rgb.step_with_inputs(&eff_cfg, dbus.as_ref(), Some(&sysfs), &inputs, now, allow_subproc).await;
                let settled = rgb.status().error.is_none()
                    && !rgb.status().backlight_off
                    && (rgb.last_written_rgb().is_some()
                        || eff_cfg.active.as_deref().unwrap_or("off") == "off");
                if settled {
                    last_rgb_profile = cur_st.profile.clone();
                    last_rgb_cfg = Some(eff_cfg);
                }
                let mut fx = rgb.status().clone();
                fx.is_override = fx.is_override || is_ov;
                if fx != last_fx_status {
                    last_fx_status = fx.clone();
                    hub.broadcast(&IpcEvent::new(
                        IpcEventKind::EffectsChanged,
                        now,
                        serde_json::to_value(&fx).unwrap_or_default(),
                    )).await;
                }
                cur_st.effects = fx;
                if cur_st.dgpu_active != last_dgpu_active {
                    last_dgpu_active = cur_st.dgpu_active;
                    hub.broadcast(&IpcEvent::new(
                        IpcEventKind::CulpritsChanged,
                        now,
                        json!({"dgpu_active": cur_st.dgpu_active}),
                    ))
                    .await;
                }
                let changed = tracker.maybe_write(&cur_st, false);
                let state_prof = cur_st.profile.clone();
                *shared_status.lock().await = cur_st;
                if changed {
                    hub.broadcast(&IpcEvent::new(IpcEventKind::StateUpdated, now, json!({"running": true, "profile": state_prof}))).await;
                }
            }
            _ = async {
                match rgb_active {
                    Some(dur) => tokio::time::sleep(dur).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let now = now_unix_s();
                let cur_cfg = cfg.lock().await.clone();
                let (eff_cfg, is_ov) = effective_effects(&cur_cfg.effects, &effect_override);
                let mut cur_st = shared_status.lock().await.clone();
                if let Ok(live_p) = sysfs.get_profile() {
                    cur_st.profile = Some(live_p.as_str().to_string());
                }
                let inputs = collect_rgb_inputs(&sysfs, dbus.as_ref(), &eff_cfg, &cur_st, now, &mut cpu_sampler, &dgpu_sm).await;
                let _ = rgb.step_with_inputs(&eff_cfg, dbus.as_ref(), Some(&sysfs), &inputs, now, allow_subproc).await;
                last_rgb_profile = cur_st.profile.clone();
                last_rgb_cfg = Some(eff_cfg);
                let mut fx = rgb.status().clone();
                fx.is_override = fx.is_override || is_ov;
                if fx != last_fx_status {
                    last_fx_status = fx.clone();
                    hub.broadcast(&IpcEvent::new(
                        IpcEventKind::EffectsChanged,
                        now,
                        serde_json::to_value(&fx).unwrap_or_default(),
                    )).await;
                    cur_st.effects = fx;
                    cur_st.updated_ts = now;
                    tracker.maybe_write(&cur_st, false);
                    *shared_status.lock().await = cur_st;
                }
            }
            _ = tokio::time::sleep_until(next_house_at) => {
                next_house_at = tokio::time::Instant::now() + house_cadence;
                let now = now_unix_s();
                let now_mono = mono_start.elapsed().as_secs_f64();
                let cur_prev = cfg.lock().await.clone();
                if let Some(reloaded) = cfg_watcher.poll_if_changed(&cur_prev) {
                    sync_automation_from_cfg(&mut *auto_eng.lock().await, &reloaded);
                    *cfg.lock().await = reloaded;
                    rgb.invalidate_cache();
                }
                let cur_cfg = cfg.lock().await.clone();
                if cur_cfg.effects != prev_cfg_snapshot.effects {
                    prev_cfg_snapshot = cur_cfg.clone();
                    rgb.invalidate_cache();
                }
                let scens = cur_cfg.all_scenarios();
                let need_auto_procs = {
                    let eng = auto_eng.lock().await;
                    (cur_cfg.automation.enabled || cur_cfg.display.enabled)
                        && eng.rules().iter().any(|r| r.enabled && matches!(r.trigger, asusius_core::automation::RuleTrigger::App { .. }))
                };
                let procs = if cur_cfg.game_mode.enabled || need_auto_procs {
                    walker_was_active = true;
                    walker.walk(sysfs.root(), now)
                } else {
                    if walker_was_active {
                        walker_was_active = false;
                        walker.clear();
                        asusius_sys::mem::trim_heap();
                    }
                    Vec::new()
                };
                let (tr, gm_active, gm_sc, gm_owner) = {
                    let mut g = gm.lock().await;
                    let tr = g.step(&cur_cfg.game_mode, &scens, &procs, &sysfs, dbus.as_ref(), now).await;
                    (
                        tr,
                        g.is_game_mode_active(),
                        g.active_scenario_id().map(ToString::to_string),
                        g.active_owner(),
                    )
                };
                if matches!(tr, GameModeTransition::Activated(_) | GameModeTransition::Restored(_)) {
                    let ev = IpcEvent::new(
                        IpcEventKind::ScenarioChanged,
                        now,
                        json!({"active": gm_sc.is_some(), "scenario": gm_sc, "owner": gm_owner}),
                    );
                    hub.broadcast(&ev).await;
                }

                let mut cur_st = collect_status(
                    &sysfs,
                    gm_sc.as_deref(),
                    gm_active,
                    no_new_privs,
                    true,
                    now,
                )
                .with_scenario_owner(gm_owner);

                if (cur_cfg.automation.enabled || cur_cfg.display.enabled)
                    && (now_mono - last_auto_poll_mono) >= cur_cfg.automation.poll_s.clamp(0.5, 60.0)
                {
                    last_auto_poll_mono = now_mono;
                    let world = collect_world_state(&sysfs, cur_st.profile.clone(), &procs, now);
                    let updated_kbd = Arc::new(std::sync::Mutex::new(None));
                    let sink = LiveAutomationSink {
                        sysfs: &sysfs,
                        dbus: dbus.as_ref(),
                        effect_override: &effect_override,
                        saved_kbd_under_fx: rgb.saved_effect().cloned(),
                        updated_kbd: updated_kbd.clone(),
                        wake_notify: Some(&wake_notify),
                        fake_display: fake_display.as_ref(),
                        display_bus: Some(&display_bus),
                    };
                    let step_out = auto_eng.lock().await.step(&world, now_mono, &sink).await;
                    if let Ok(Some(eff)) = updated_kbd.lock().map(|g| g.clone()) {
                        rgb.set_saved_effect(eff);
                    }
                    if !step_out.log.is_empty() {
                        if let Ok(p) = sysfs.get_profile() {
                            cur_st.profile = Some(p.as_str().to_string());
                        }
                    }
                    let _ = append_automation_log(st_dir, &step_out.log);
                    cur_st.active_rules = step_out
                        .active
                        .into_iter()
                        .filter(|id| !id.starts_with("__display-"))
                        .collect();
                    cur_st.automation_holders = step_out.holders;
                } else {
                    let has_holders = !auto_eng.lock().await.holders().is_empty();
                    if !cur_cfg.automation.enabled
                        && !cur_cfg.display.enabled
                        && has_holders
                        && (now_mono - last_auto_poll_mono) >= cur_cfg.automation.poll_s.clamp(0.5, 60.0)
                    {
                        last_auto_poll_mono = now_mono;
                        let updated_kbd = Arc::new(std::sync::Mutex::new(None));
                        let sink = LiveAutomationSink {
                            sysfs: &sysfs,
                            dbus: dbus.as_ref(),
                            effect_override: &effect_override,
                            saved_kbd_under_fx: rgb.saved_effect().cloned(),
                            updated_kbd: updated_kbd.clone(),
                            wake_notify: Some(&wake_notify),
                            fake_display: fake_display.as_ref(),
                            display_bus: Some(&display_bus),
                        };
                        let rec = auto_eng.lock().await.reconcile_disabled(now as i64, &sink).await;
                        if let Ok(Some(eff)) = updated_kbd.lock().map(|g| g.clone()) {
                            rgb.set_saved_effect(eff);
                        }
                        let _ = append_automation_log(st_dir, &rec.log);
                        cur_st.active_rules = rec
                            .active
                            .into_iter()
                            .filter(|id| !id.starts_with("__display-"))
                            .collect();
                        cur_st.automation_holders = rec.holders;
                    } else {
                        let eng = auto_eng.lock().await;
                        cur_st.active_rules = eng
                            .active_ids()
                            .into_iter()
                            .filter(|id| !id.starts_with("__display-"))
                            .collect();
                        cur_st.automation_holders = eng.holders();
                    }
                }

                if cur_cfg.kbd_idle.enabled
                    || cur_cfg.kbd_idle.ac_brightness.is_some()
                    || cur_cfg.kbd_idle.battery_brightness.is_some()
                    || kbd_idle.dimmed
                {
                    let idle_ms = if cur_cfg.kbd_idle.enabled {
                        query_session_idle_ms(&mut session_bus, &mut idle_backoff_until).await
                    } else {
                        None
                    };
                    if kbd_idle
                        .step_with_idle_ms(
                            &cur_cfg.kbd_idle,
                            sysfs.on_ac(),
                            idle_ms,
                            &sysfs,
                            dbus.as_ref(),
                        )
                        .await
                    {
                        rgb.refresh_brightness_next_tick();
                    }
                }

                if let Some(restored_lim) =
                    step_one_shot_charge(st_dir, &sysfs, dbus.as_ref(), now as i64, false).await
                {
                    cur_st.battery_threshold = Some(restored_lim);
                }

                if cur_st.profile != last_profile {
                    last_profile = cur_st.profile.clone();
                    rgb.invalidate_cache();
                    dbus.invalidate_kbd_cache().await;
                    let parsed_prof = cur_st
                        .profile
                        .as_deref()
                        .and_then(|s| Profile::parse(s).ok());
                    let cleared_sc = gm.lock().await.reconcile_external_profile(parsed_prof);
                    if let Some(sc_id) = cleared_sc {
                        cur_st.active_scenario = None;
                        cur_st.active_scenario_owner = None;
                        cur_st.game_mode_active = false;
                        hub.broadcast(&IpcEvent::new(
                            IpcEventKind::ScenarioChanged,
                            now,
                            json!({
                                "active": false,
                                "scenario": serde_json::Value::Null,
                                "previous_scenario": sc_id,
                                "reason": "external_profile_change"
                            }),
                        ))
                        .await;
                    }
                    if let Some(ref p_str) = cur_st.profile {
                        hub.broadcast(&IpcEvent::new(
                            IpcEventKind::ProfileChanged,
                            now,
                            json!({"profile": p_str}),
                        ))
                        .await;
                    }
                }

                let cur_on_ac = sysfs.on_ac();
                let ac_changed = cur_on_ac != last_on_ac;
                if ac_changed {
                    last_on_ac = cur_on_ac;
                    rgb.invalidate_cache();
                    dbus.invalidate_kbd_cache().await;
                }

                let (eff_cfg, is_ov) = effective_effects(&cur_cfg.effects, &effect_override);
                let rgb_needs_tick = is_animated_effect(&eff_cfg)
                    || eff_cfg.active.as_deref() == Some("night")
                    || rgb.needs_flash_step(now)
                    || rgb.needs_retry(now)
                    || ac_changed
                    || cur_st.profile != last_rgb_profile
                    || last_rgb_cfg.as_ref() != Some(&eff_cfg);
                if rgb_needs_tick {
                    let inputs = collect_rgb_inputs(&sysfs, dbus.as_ref(), &eff_cfg, &cur_st, now, &mut cpu_sampler, &dgpu_sm).await;
                    let _ = rgb.step_with_inputs(&eff_cfg, dbus.as_ref(), Some(&sysfs), &inputs, now, allow_subproc).await;
                    let settled = rgb.status().error.is_none()
                        && !rgb.status().backlight_off
                        && (rgb.last_written_rgb().is_some()
                            || eff_cfg.active.as_deref().unwrap_or("off") == "off");
                    if settled {
                        last_rgb_profile = cur_st.profile.clone();
                        last_rgb_cfg = Some(eff_cfg);
                    }
                }
                let mut fx = rgb.status().clone();
                fx.is_override = fx.is_override || is_ov;
                if fx != last_fx_status {
                    last_fx_status = fx.clone();
                    hub.broadcast(&IpcEvent::new(
                        IpcEventKind::EffectsChanged,
                        now,
                        serde_json::to_value(&fx).unwrap_or_default(),
                    )).await;
                }
                cur_st.effects = fx;

                {
                    let mut sm = dgpu_sm.lock().await;
                    let _ = analytics.maybe_sample_with_sm(&sysfs, &mut sm, gm_sc.as_deref(), now);
                }
                record_battery_voltage_if_due(&sysfs, st_dir, now, &mut last_volt_ts);

                let metered_cooldown_ok = last_metered_skip_mono
                    .is_none_or(|t| (now_mono - t) >= 300.0);
                if metered_cooldown_ok && scheduler.is_due_time_only(&cur_cfg.updates, now) {
                    let metered = if cur_cfg.updates.respect_metered {
                        dbus.is_metered().await.unwrap_or(false)
                    } else {
                        false
                    };
                    if metered {
                        last_metered_skip_mono = Some(now_mono);
                    } else if scheduler.is_due(&cur_cfg.updates, now, false)
                        && !sysfs.is_fake()
                        && updates_busy
                            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                    {
                        last_metered_skip_mono = None;
                        scheduler.record_run(now, false);
                        let busy = updates_busy.clone();
                        let hub_bg = hub.clone();
                        let st_dir_bg = st_dir.to_path_buf();
                        let skip_unreach = cur_cfg.updates.skip_unreachable;
                        let notify_on = cur_cfg.updates.notify;
                        let enabled_sources = cur_cfg.updates.sources.clone();
                        tokio::spawn(async move {
                            let runner = SystemUpdatesRunner::default();
                            if let Ok(rep) = runner
                                .check_with_sources_and_mode(
                                    Path::new("/"),
                                    true,
                                    skip_unreach,
                                    false,
                                    Some(&enabled_sources),
                                )
                                .await
                            {
                                let _ = write_updates_cache(&rep);
                                let cnt = rep.update_count();
                                let sec = rep.security_count();
                                if notify_on && cnt > 0 {
                                    maybe_notify_updates(&st_dir_bg, &rep).await;
                                }
                                let ts = now_unix_s();
                                hub_bg
                                    .broadcast(&IpcEvent::new(
                                        IpcEventKind::UpdatesChanged,
                                        ts,
                                        json!({
                                            "due": false,
                                            "count": cnt,
                                            "security_count": sec,
                                            "ts": ts,
                                        }),
                                    ))
                                    .await;
                            }
                            busy.store(false, Ordering::SeqCst);
                            asusius_sys::mem::trim_heap();
                        });
                    }
                }

                if cur_st.dgpu_active != last_dgpu_active {
                    last_dgpu_active = cur_st.dgpu_active;
                    hub.broadcast(&IpcEvent::new(
                        IpcEventKind::CulpritsChanged,
                        now,
                        json!({"dgpu_active": cur_st.dgpu_active}),
                    ))
                    .await;
                }
                let changed = tracker.maybe_write(&cur_st, false);
                let state_prof = cur_st.profile.clone();
                *shared_status.lock().await = cur_st;
                if changed {
                    hub.broadcast(&IpcEvent::new(IpcEventKind::StateUpdated, now, json!({"running": true, "profile": state_prof}))).await;
                }
            }
            _ = async {
                if let Some(s) = &mut sigterm {
                    s.recv().await
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => break,
            _ = async {
                if let Some(s) = &mut sigint {
                    s.recv().await
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => break,
            _ = async {
                if let Some(rx) = &mut ext_rx {
                    while !*rx.borrow() {
                        if rx.changed().await.is_err() {
                            return None;
                        }
                    }
                    Some(())
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => break,
        }
    }

    accept_task.abort();
    if let Some(t) = sys_signal_task {
        t.abort();
    }
    prof_watch_stop.store(true, Ordering::Relaxed);
    if let Some(h) = prof_watch_handle {
        let _ = h.join();
    }
    if let Some((reader, forwarder)) = evdev_gesture_task {
        reader.abort();
        forwarder.abort();
    }
    hub.broadcast(&IpcEvent::new(
        IpcEventKind::DaemonStopping,
        now_unix_s(),
        json!({}),
    ))
    .await;
    rgb.shutdown_and_restore(dbus.as_ref()).await;
    {
        let updated_kbd = Arc::new(std::sync::Mutex::new(None));
        let sink = LiveAutomationSink {
            sysfs: &sysfs,
            dbus: dbus.as_ref(),
            effect_override: &effect_override,
            saved_kbd_under_fx: None,
            updated_kbd,
            wake_notify: None,
            fake_display: fake_display.as_ref(),
            display_bus: Some(&display_bus),
        };
        let shut_log = auto_eng
            .lock()
            .await
            .shutdown(now_unix_s() as i64, &sink)
            .await;
        let _ = append_automation_log(st_dir, &shut_log);
    }
    let (shut_sc, shut_owner) = {
        let mut g = gm.lock().await;
        let _ = g.restore_on_shutdown(&sysfs, dbus.as_ref()).await;
        (
            g.active_scenario_id().map(ToString::to_string),
            g.active_owner(),
        )
    };
    let final_st = collect_status(
        &sysfs,
        shut_sc.as_deref(),
        false,
        no_new_privs,
        false,
        now_unix_s(),
    )
    .with_scenario_owner(shut_owner);
    tracker.maybe_write(&final_st, true);
    let _ = std::fs::remove_file(&sock_path);
    Ok(())
}

fn record_battery_voltage_if_due(
    sysfs: &SysfsBackend,
    st_dir: &Path,
    now_s: f64,
    last_volt_ts: &mut f64,
) {
    if sysfs.is_fake() || (now_s - *last_volt_ts) < 60.0 {
        return;
    }
    *last_volt_ts = now_s;
    let summary = sysfs.read_battery_health_summary();
    let Some(v) = summary.voltage_v else {
        return;
    };
    let state_code = match summary.status.as_deref() {
        Some("Charging") => 1,
        Some("Discharging") => 2,
        Some("Full") => 4,
        _ => 0,
    };
    let _ = upower_state_text(state_code);
    let store = LocalVoltageStore::new(st_dir.join("voltage.jsonl"));
    let _ = store.record(VoltageSample {
        ts: now_s,
        device: "BAT".into(),
        voltage_v: v,
        state: state_code,
    });
}

async fn maybe_notify_updates(st_dir: &Path, report: &UpdatesReport) {
    let items: Vec<String> = report
        .items()
        .into_iter()
        .filter(|i| i.apply_method != "reboot")
        .map(|i| format!("{}={}", i.id, i.available.as_deref().unwrap_or("")))
        .collect();
    if items.is_empty() {
        return;
    }
    let marker = st_dir.join("updates-notified.json");
    if let Ok(raw) = std::fs::read_to_string(&marker) {
        if let Ok(prev) = serde_json::from_str::<Vec<String>>(&raw) {
            if prev == items {
                return;
            }
        }
    }
    let count = report.update_count();
    let sec = report.security_count();
    let summary = if sec > 0 {
        format!("{count} updates available ({sec} security)")
    } else {
        format!("{count} updates available")
    };
    let body = report
        .items()
        .into_iter()
        .take(5)
        .map(|i| i.name.clone())
        .collect::<Vec<_>>()
        .join(", ");
    if let Ok(conn) = zbus::Connection::session().await {
        if let Ok(proxy) = zbus::Proxy::new(
            &conn,
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
        )
        .await
        {
            let hints: BTreeMap<&str, zbus::Variant<'_>> = BTreeMap::new();
            let actions: Vec<&str> = Vec::new();
            if proxy
                .call::<_, _, u32>(
                    "Notify",
                    &(
                        "Asusius",
                        0u32,
                        "software-update-available-symbolic",
                        summary.as_str(),
                        body.as_str(),
                        actions,
                        hints,
                        6000i32,
                    ),
                )
                .await
                .is_ok()
            {
                let _ = write_json_atomic(&marker, &items, false);
            }
        }
    }
}

async fn collect_rgb_inputs(
    sysfs: &SysfsBackend,
    dbus: &dyn DbusTransport,
    cfg: &EffectsConfig,
    cur_st: &DaemonStatus,
    now_s: f64,
    cpu_sampler: &mut CpuTotalSampler,
    dgpu_sm: &Arc<Mutex<DgpuStateMachine>>,
) -> RgbInputs {
    let active = cfg.active.as_deref().unwrap_or("off");
    let mut inputs = RgbInputs::default();
    if active == "profile" {
        if let Some(p) = cur_st
            .profile
            .as_deref()
            .and_then(|s| Profile::parse(s).ok())
        {
            inputs.profile = Some(p);
        } else if let Ok((p, _)) = dbus.get_profile().await {
            inputs.profile = Some(p);
        }
    } else if active == "temperature" {
        inputs.cpu_temp_c = sysfs.read_cpu_temp_c();
        let src = crate::rgb::param_get(cfg, "temperature", "source")
            .and_then(|v| v.as_str())
            .unwrap_or("max");
        if src != "cpu" && cur_st.dgpu_active && !sysfs.is_fake() {
            if let Some(dev) = sysfs
                .display_devices()
                .into_iter()
                .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"))
            {
                let mut sm = dgpu_sm.lock().await;
                if let Some(snap) = sm.sample(&dev.dir, &dev.addr, now_s).snapshot {
                    inputs.gpu_temp_c = snap.temp_c;
                }
            }
        }
    } else if active == "cpu" {
        inputs.cpu_load = cpu_sampler.sample(sysfs.root());
    } else if active == "night" {
        inputs.local_minutes_of_day = local_minutes_of_day(now_s as i64);
    }
    inputs
}

pub async fn step_one_shot_charge(
    st_dir: &Path,
    sysfs: &SysfsBackend,
    dbus: &dyn DbusTransport,
    now_s: i64,
    after_startup_or_resume: bool,
) -> Option<i64> {
    let mut st = load_one_shot_charge_state(st_dir)?;
    let asusd_on = asusd_is_running(dbus).await;
    let cur = if let Ok(v) = sysfs.get_battery_threshold() {
        if asusd_on {
            dbus.get_battery_threshold().await.ok().or(Some(v))
        } else {
            Some(v)
        }
    } else if asusd_on {
        dbus.get_battery_threshold().await.ok()
    } else {
        None
    };
    if cur == Some(100) && !st.saw_hundred {
        st.saw_hundred = true;
        let _ = save_one_shot_charge_state(st_dir, &st);
    }

    let (bat_pct, bat_status, _) = sysfs.read_battery_snapshot();
    let on_ac = sysfs.on_ac();
    let full = bat_status
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("Full"))
        || (bat_pct.is_some_and(|p| p >= 99)
            && bat_status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("Not charging")));
    let unplugged = on_ac == Some(false);
    let drifted_wrong = cur.is_some_and(|c| c < 100 && c != st.restore_limit);
    let reverted_clean = st.saw_hundred && cur == Some(st.restore_limit);
    let post_resume_below_100 = after_startup_or_resume && cur.is_some_and(|c| c < 100);

    if reverted_clean && !drifted_wrong {
        clear_one_shot_charge_state(st_dir);
        return None;
    }

    let elapsed_s = now_s.saturating_sub(st.started_ts);
    let should_restore = drifted_wrong
        || post_resume_below_100
        || (st.saw_hundred && (unplugged || full))
        || (elapsed_s >= 15 && (unplugged || full));
    if !should_restore {
        return None;
    }

    let ok = (!asusd_on && sysfs.set_battery_threshold(st.restore_limit).is_ok())
        || (asusd_on && dbus.set_battery_threshold(st.restore_limit).await.is_ok())
        || (asusd_on && sysfs.set_battery_threshold(st.restore_limit).is_ok());
    if ok {
        clear_one_shot_charge_state(st_dir);
        Some(st.restore_limit)
    } else {
        None
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareRestoreReport {
    pub skipped_asusd_active: bool,
    pub applied_direct: Vec<String>,
    pub applied_helper: Vec<String>,
    pub deferred_privilege: Vec<String>,
    pub skipped_unchanged: usize,
    pub errors: Vec<String>,
}

/// Return actionable standalone battery charge-limit warnings after a boot/resume restore.
pub fn standalone_battery_restore_warnings(
    st_dir: &Path,
    sysfs_root: &Path,
    report: &HardwareRestoreReport,
) -> Vec<String> {
    if report.skipped_asusd_active {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    if load_hardware_state(st_dir).battery_limit.is_none() {
        if let Some(lim) =
            asusius_sys::sysfs::read_asusd_ron_charge_limit(sysfs_root).filter(|&v| v < 100)
        {
            warnings.push(format!(
                "asusd is inactive and hardware-state.json has battery_limit: None, while /etc/asusd/asusd.ron sets charge_control_end_threshold={lim}% — run `asusius battery limit {lim}` so Asusius persists it across reboots"
            ));
        }
    }
    if report
        .deferred_privilege
        .iter()
        .any(|p| p.contains("charge_control_end_threshold"))
    {
        warnings.push(
            "standalone battery charge-limit restore was deferred (charge_control_end_threshold is root-only under asusiusd NoNewPrivileges=yes) — install 99-asusius.rules and join group asusius, or apply from GUI/CLI".into(),
        );
    }
    warnings
}

/// Restore saved standalone hardware state on boot or resume when `asusd` is absent (or disabled
/// via `ASUSIUS_DISABLE_ASUSD`). Never overwrites unchanged knobs (preserving rebootless MUX state).
pub async fn restore_saved_hardware_state(
    st_dir: &Path,
    sysfs: &SysfsBackend,
    dbus: &dyn DbusTransport,
    no_new_privs: bool,
    helper_bin: Option<&Path>,
    use_pkexec: bool,
) -> HardwareRestoreReport {
    let mut report = HardwareRestoreReport::default();
    if asusd_is_running(dbus).await {
        report.skipped_asusd_active = true;
        return report;
    }
    let state = load_hardware_state(st_dir);
    if state.is_empty() {
        return report;
    }

    // Keep each logical operation (single knob or full 17-pair fan curve) atomic across chunks
    // and never write `pwm{ch}_enable` when an `auto_point*` write failed or needed elevation.
    let mut groups: Vec<Vec<(String, String)>> = Vec::new();
    let mut profile_switched = true;

    if let Some(prof) = state.profile {
        if sysfs.get_profile().ok() == Some(prof) {
            report.skipped_unchanged += 1;
        } else {
            match sysfs.profile_write_pair(prof) {
                Ok(p) => groups.push(vec![p]),
                Err(e) => {
                    profile_switched = false;
                    report.errors.push(format!("profile: {e}"));
                }
            }
        }
    }

    let active_prof = if profile_switched {
        state.profile.or_else(|| sysfs.get_profile().ok())
    } else {
        sysfs.get_profile().ok()
    };
    let switching_profile = state
        .profile
        .is_some_and(|p| sysfs.get_profile().ok() != Some(p))
        && profile_switched;
    if let Some(prof) = active_prof {
        if let Some(saved_curves) = state.fan_curves.get(prof.as_str()) {
            let live_curves = if switching_profile {
                Vec::new()
            } else {
                sysfs.get_fan_curves().unwrap_or_default()
            };
            for curve in saved_curves {
                if !switching_profile
                    && live_curves
                        .iter()
                        .any(|lc| lc.fan.eq_ignore_ascii_case(&curve.fan) && lc == curve)
                {
                    report.skipped_unchanged += 1;
                } else {
                    match sysfs.fan_curve_write_pairs(curve) {
                        Ok(cp) => groups.push(cp),
                        Err(e) => report.errors.push(format!("fan curve {}: {e}", curve.fan)),
                    }
                }
            }
        }
    }

    // Never clobber an active one-shot 100% charge window.
    if load_one_shot_charge_state(st_dir).is_none() {
        if let Some(lim) = state.battery_limit {
            if sysfs.get_battery_threshold().ok() == Some(lim) {
                report.skipped_unchanged += 1;
            } else {
                match sysfs.battery_threshold_write_pair(lim) {
                    Ok(p) => groups.push(vec![p]),
                    Err(e) => report.errors.push(format!("battery_limit: {e}")),
                }
            }
        }
    }

    if let Some(bri) = state.kbd_brightness {
        if sysfs.get_kbd_brightness().ok().map(|b| b.0) == Some(bri) {
            report.skipped_unchanged += 1;
        } else {
            match sysfs.kbd_brightness_write_pair(bri) {
                Ok(p) => groups.push(vec![p]),
                Err(e) => report.errors.push(format!("kbd_brightness: {e}")),
            }
        }
    }

    if let Some(ref mode) = state.kbd_rgb_mode {
        if sysfs.has_kbd_rgb_sysfs() {
            match sysfs.kbd_rgb_mode_write_pair(mode) {
                Ok(p) => groups.push(vec![p]),
                Err(e) => report.errors.push(format!("kbd_rgb_mode: {e}")),
            }
        }
    }

    if let Some(ref rgb_state) = state.kbd_rgb_state {
        if sysfs.has_kbd_rgb_state_sysfs() {
            match sysfs.kbd_rgb_state_write_pair(rgb_state) {
                Ok(p) => groups.push(vec![p]),
                Err(e) => report.errors.push(format!("kbd_rgb_state: {e}")),
            }
        }
    }

    for (name, &val) in &state.armoury_attrs {
        if asusius_core::models::firmware_attr_read_only(name) {
            continue;
        }
        // Never rewrite an armoury attribute (especially gpu_mux_mode / dgpu_disable)
        // unless its live value was positively read and differs from the saved value.
        let Some(cur) = sysfs.get_armoury_attr_i64(name) else {
            continue;
        };
        if cur == val {
            report.skipped_unchanged += 1;
            continue;
        }
        match sysfs.armoury_attr_write_pair(name, val) {
            Ok(p) => groups.push(vec![p]),
            Err(asusius_core::AsusiusError::Validation(msg)) if msg.contains("read-only") => {
                continue;
            }
            Err(e) => report.errors.push(format!("armoury {name}: {e}")),
        }
    }

    let mut helper_groups: Vec<Vec<(String, String)>> = Vec::new();
    for group in groups {
        let mut group_needs_helper = false;
        let mut group_failed = false;
        for (idx, (abs, val)) in group.iter().enumerate() {
            let target = sysfs.root().join(abs.trim_start_matches('/'));
            match std::fs::write(&target, val) {
                Ok(()) => report.applied_direct.push(abs.clone()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    if idx == 0 {
                        group_needs_helper = true;
                    } else {
                        // Queue the entire remaining group (or full curve) together.
                        group_needs_helper = true;
                    }
                    break;
                }
                Err(e) => {
                    report.errors.push(format!("{abs}: {e}"));
                    group_failed = true;
                    break;
                }
            }
        }
        if group_needs_helper && !group_failed {
            helper_groups.push(group);
        }
    }

    if !helper_groups.is_empty() {
        let can_invoke_helper = if use_pkexec {
            !no_new_privs
        } else {
            helper_bin.is_some()
        };
        if !can_invoke_helper {
            for grp in helper_groups {
                report
                    .deferred_privilege
                    .extend(grp.into_iter().map(|(p, _)| p));
            }
        } else {
            let mut batch: Vec<(String, String)> = Vec::new();
            for grp in helper_groups {
                if !batch.is_empty() && batch.len() + grp.len() > 64 {
                    if let Err(e) = write_via_helper_async(&batch, helper_bin, use_pkexec).await {
                        report.errors.push(format!("helper: {e}"));
                        return report;
                    }
                    report
                        .applied_helper
                        .extend(batch.drain(..).map(|(p, _)| p));
                }
                batch.extend(grp);
            }
            if !batch.is_empty() {
                match write_via_helper_async(&batch, helper_bin, use_pkexec).await {
                    Ok(()) => report
                        .applied_helper
                        .extend(batch.into_iter().map(|(p, _)| p)),
                    Err(e) => report.errors.push(format!("helper: {e}")),
                }
            }
        }
    }

    report
}

pub fn default_paths() -> (PathBuf, PathBuf, PathBuf) {
    (config_dir().join("config.json"), runtime_dir(), state_dir())
}

#[cfg(test)]
mod display_auto_tests {
    use super::*;
    use asusius_core::config::DisplayAutoConfig;
    use asusius_sys::dbus::MockDbusTransport;
    use asusius_sys::display::{DisplayConfigBackend, FakeDisplayConfig};

    #[tokio::test]
    async fn display_auto_rules_switch_ac_battery_and_restore_baseline() {
        let mut cfg = AppConfig {
            display: DisplayAutoConfig {
                enabled: true,
                connector: None,
                ac_hz: Some(165.0),
                battery_hz: Some(60.0),
            },
            ..Default::default()
        };
        let mut eng = AutomationEngine::new(false, false);
        sync_automation_from_cfg(&mut eng, &cfg);
        assert_eq!(eng.rules().len(), 2);

        let sysfs = SysfsBackend::with_simulated_root(
            std::env::temp_dir().join(format!("asusius-display-auto-{}", std::process::id())),
        )
        .unwrap();
        let dbus = MockDbusTransport::default();
        let effect_ov = std::sync::Mutex::new(None);
        let fake_disp = FakeDisplayConfig::default();
        // FakeDisplayConfig starts at 165 Hz on eDP-1.
        let sink = LiveAutomationSink {
            sysfs: &sysfs,
            dbus: &dbus,
            effect_override: &effect_ov,
            saved_kbd_under_fx: None,
            updated_kbd: Arc::new(std::sync::Mutex::new(None)),
            wake_notify: None,
            fake_display: Some(&fake_disp),
            display_bus: None,
        };

        let mut st = asusius_core::automation::WorldState {
            on_ac: Some(false),
            ..Default::default()
        };
        let _ = eng.step(&st, 0.0, &sink).await;
        let _ = eng.step(&st, 3.0, &sink).await;
        let after_bat = fake_disp.get_state().await.unwrap();
        assert!(
            (after_bat.monitors[0].current_mode().unwrap().refresh_hz - 60.0).abs() < 0.1,
            "expected battery rule to switch display to 60 Hz"
        );

        // Switching to AC picks AC 165 Hz rule.
        st.on_ac = Some(true);
        let _ = eng.step(&st, 4.0, &sink).await;
        let _ = eng.step(&st, 7.0, &sink).await;
        let after_ac = fake_disp.get_state().await.unwrap();
        assert!(
            (after_ac.monitors[0].current_mode().unwrap().refresh_hz - 165.0).abs() < 0.1,
            "expected AC rule to switch display to 165 Hz"
        );

        // Put back on battery (60 Hz), then disable display automation -> restores 165 Hz baseline.
        st.on_ac = Some(false);
        let _ = eng.step(&st, 8.0, &sink).await;
        let _ = eng.step(&st, 11.0, &sink).await;
        cfg.display.enabled = false;
        sync_automation_from_cfg(&mut eng, &cfg);
        let _ = eng.step(&st, 12.0, &sink).await;
        let restored = fake_disp.get_state().await.unwrap();
        assert!(
            (restored.monitors[0].current_mode().unwrap().refresh_hz - 165.0).abs() < 0.1,
            "expected disabling display auto to restore 165 Hz baseline"
        );
    }

    #[tokio::test]
    async fn kbd_idle_controller_dims_and_restores_without_clobbering_manual_edit() {
        let cfg = asusius_core::config::KbdIdleConfig {
            enabled: true,
            ac_timeout_s: 300,
            battery_timeout_s: 30,
            ac_brightness: None,
            battery_brightness: None,
        };
        let sysfs = SysfsBackend::with_simulated_root(
            std::env::temp_dir().join(format!("asusius-kbd-idle-{}", std::process::id())),
        )
        .unwrap();
        let dbus = MockDbusTransport::default();
        *dbus.kbd_brightness.lock().unwrap() = (3, 3);
        let mut ctrl = KbdIdleController::default();

        // Still under battery threshold (20s < 30s) -> unchanged.
        assert!(
            !ctrl
                .step_with_idle_ms(&cfg, Some(false), Some(20_000), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 3);

        // Cross battery threshold (35s >= 30s) -> dims to 0.
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(false), Some(35_000), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 0);

        // User wakes up -> restores prior 3.
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(false), Some(100), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 3);

        // Dim again, then user manually raises brightness to 2 while still idle -> resume preserves 2.
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(false), Some(40_000), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 0);
        *dbus.kbd_brightness.lock().unwrap() = (2, 3);
        assert!(
            !ctrl
                .step_with_idle_ms(&cfg, Some(false), Some(50), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 2);
    }

    #[tokio::test]
    async fn kbd_idle_controller_ac_battery_transitions_and_resume() {
        let cfg = asusius_core::config::KbdIdleConfig {
            enabled: true,
            ac_timeout_s: 300,
            battery_timeout_s: 30,
            ac_brightness: Some(3),
            battery_brightness: Some(1),
        };
        let sysfs = SysfsBackend::with_simulated_root(
            std::env::temp_dir().join(format!("asusius-kbd-ac-bat-{}", std::process::id())),
        )
        .unwrap();
        let dbus = MockDbusTransport::default();
        *dbus.kbd_brightness.lock().unwrap() = (2, 3);
        let mut ctrl = KbdIdleController::default();

        // First observation records AC without overriding current manual level 2.
        assert!(
            !ctrl
                .step_with_idle_ms(&cfg, Some(true), Some(100), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 2);

        // AC -> battery transition applies battery_brightness=1.
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(false), Some(100), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 1);

        // Manual edit on battery is preserved while still on battery.
        *dbus.kbd_brightness.lock().unwrap() = (2, 3);
        assert!(
            !ctrl
                .step_with_idle_ms(&cfg, Some(false), Some(100), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 2);

        // Dim while on battery (saved=2), then plug in AC while still past AC timeout -> saved updates to 3, stays 0.
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(false), Some(310_000), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 0);
        assert!(
            !ctrl
                .step_with_idle_ms(&cfg, Some(true), Some(310_000), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 0);
        // Waking up restores AC brightness (3).
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(true), Some(50), &sysfs, &dbus)
                .await
        );
        assert_eq!(dbus.get_kbd_brightness().await.unwrap().0, 3);

        // Dim again, then on_resume clears dimmed state and last_on_ac.
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(true), Some(310_000), &sysfs, &dbus)
                .await
        );
        assert!(ctrl.dimmed);
        ctrl.on_resume();
        assert!(!ctrl.dimmed);
        assert_eq!(ctrl.saved_brightness, None);
        assert_eq!(ctrl.last_on_ac, None);
    }

    #[test]
    fn screensaver_idle_to_ms_handles_kde_ms_and_freedesktop_seconds() {
        assert_eq!(screensaver_idle_to_ms(1500, Some("KDE")), 1500);
        assert_eq!(screensaver_idle_to_ms(1500, Some("kde-plasma")), 1500);
        assert_eq!(screensaver_idle_to_ms(1500, Some("ubuntu:KDE")), 1500);
        assert_eq!(screensaver_idle_to_ms(45, Some("XFCE")), 45_000);
        assert_eq!(screensaver_idle_to_ms(45, Some("COSMIC")), 45_000);
        assert_eq!(screensaver_idle_to_ms(45, Some("Hyprland")), 45_000);
        assert_eq!(screensaver_idle_to_ms(45, Some("GNOME")), 45_000);
        assert_eq!(screensaver_idle_to_ms(45, None), 45_000);
    }

    #[tokio::test]
    async fn kbd_idle_controller_hidraw_only_dims_and_restores() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let dev_dir = root.join("sys/class/hidraw/hidraw0/device");
        std::fs::create_dir_all(&dev_dir).unwrap();
        std::fs::write(
            dev_dir.join("uevent"),
            "HID_ID=0003:00000B05:00001970\nHID_NAME=ASUSTeK Aura\nHID_PHYS=usb-0/input0\n",
        )
        .unwrap();
        std::fs::write(
            dev_dir.join("report_descriptor"),
            [0x06, 0x31, 0xFF, 0x85, 0x5A, 0x91, 0x02],
        )
        .unwrap();
        let hid_dev = root.join("dev/hidraw0");
        std::fs::create_dir_all(hid_dev.parent().unwrap()).unwrap();
        std::fs::write(&hid_dev, []).unwrap();

        struct NoKbdDbus(MockDbusTransport);
        impl DbusTransport for NoKbdDbus {
            fn name_has_owner<'a>(
                &'a self,
                n: &'a str,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<bool>> {
                self.0.name_has_owner(n)
            }
            fn get_profile<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<(Profile, String)>>
            {
                self.0.get_profile()
            }
            fn set_profile<'a>(
                &'a self,
                p: Profile,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<String>> {
                self.0.set_profile(p)
            }
            fn get_battery_threshold<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<i64>> {
                self.0.get_battery_threshold()
            }
            fn set_battery_threshold<'a>(
                &'a self,
                p: i64,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
                self.0.set_battery_threshold(p)
            }
            fn get_gpu_status<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<
                'a,
                asusius_core::Result<asusius_core::models::GpuStatus>,
            > {
                self.0.get_gpu_status()
            }
            fn set_gpu_mode<'a>(
                &'a self,
                m: asusius_core::models::GpuMode,
            ) -> asusius_sys::dbus::BoxFuture<
                'a,
                asusius_core::Result<asusius_core::models::GpuAction>,
            > {
                self.0.set_gpu_mode(m)
            }
            fn get_kbd_rgb<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<
                'a,
                asusius_core::Result<asusius_core::models::KbdRgbState>,
            > {
                self.0.get_kbd_rgb()
            }
            fn set_kbd_effect<'a>(
                &'a self,
                e: &'a asusius_core::models::KbdEffect,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
                self.0.set_kbd_effect(e)
            }
            fn get_kbd_brightness<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<(u32, u32)>> {
                Box::pin(async {
                    Err(asusius_core::AsusiusError::BackendUnavailable(
                        "no asusd".into(),
                    ))
                })
            }
            fn set_kbd_brightness<'a>(
                &'a self,
                _l: u32,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
                Box::pin(async {
                    Err(asusius_core::AsusiusError::BackendUnavailable(
                        "no asusd".into(),
                    ))
                })
            }
            fn is_metered<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<bool>> {
                self.0.is_metered()
            }
        }

        let sysfs = SysfsBackend::with_simulated_root(root).unwrap();
        let mock = MockDbusTransport::default();
        mock.owners
            .lock()
            .unwrap()
            .insert(asusius_sys::dbus::ASUSD_BUS.into(), false);
        let dbus = NoKbdDbus(mock);
        let cfg = asusius_core::config::KbdIdleConfig {
            enabled: true,
            ac_timeout_s: 300,
            battery_timeout_s: 30,
            ac_brightness: Some(2),
            battery_brightness: Some(1),
        };
        let mut ctrl = KbdIdleController::default();

        // Record AC (2) -> transition to battery writes 1 via hidraw.
        assert!(
            !ctrl
                .step_with_idle_ms(&cfg, Some(true), Some(100), &sysfs, &dbus)
                .await
        );
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(false), Some(100), &sysfs, &dbus)
                .await
        );
        let b1 = std::fs::read(&hid_dev).unwrap();
        assert_eq!(&b1[..5], &[0x5A, 0xBA, 0xC5, 0xC4, 1]);

        // Idle dim writes 0 via hidraw.
        std::fs::write(&hid_dev, []).unwrap();
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(false), Some(35_000), &sysfs, &dbus)
                .await
        );
        let b0 = std::fs::read(&hid_dev).unwrap();
        assert_eq!(&b0[..5], &[0x5A, 0xBA, 0xC5, 0xC4, 0]);
        assert!(ctrl.dimmed);

        // Wake restores saved level (1) via hidraw.
        std::fs::write(&hid_dev, []).unwrap();
        assert!(
            ctrl.step_with_idle_ms(&cfg, Some(false), Some(50), &sysfs, &dbus)
                .await
        );
        let br = std::fs::read(&hid_dev).unwrap();
        assert_eq!(&br[..5], &[0x5A, 0xBA, 0xC5, 0xC4, 1]);
        assert!(!ctrl.dimmed);
    }

    #[test]
    fn should_wake_on_props_changed_filters_relevant_properties() {
        assert!(should_wake_on_props_changed(
            "xyz.ljones.Platform",
            ["PlatformProfile"]
        ));
        assert!(should_wake_on_props_changed(
            "xyz.ljones.Platform",
            ["ChargeControlEndThreshold"]
        ));
        assert!(should_wake_on_props_changed(
            "org.freedesktop.UPower.PowerProfiles",
            ["ActiveProfile"]
        ));
        assert!(should_wake_on_props_changed(
            "org.freedesktop.UPower",
            ["OnBattery"]
        ));
        assert!(!should_wake_on_props_changed(
            "org.freedesktop.UPower",
            ["Percentage"]
        ));
        assert!(should_wake_on_props_changed(
            "xyz.ljones.Aura",
            ["Brightness"]
        ));
        assert!(!should_wake_on_props_changed(
            "xyz.ljones.Aura",
            ["LedModeData"]
        ));
        assert!(!should_wake_on_props_changed(
            "org.freedesktop.UPower.PowerProfiles",
            ["ActiveProfileHolds"]
        ));
    }

    #[tokio::test]
    async fn step_one_shot_charge_restores_custom_75_after_wrong_80_revert_or_full_or_unplug() {
        let dir = std::env::temp_dir().join(format!("asusius-oneshot-step-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sys_root = dir.join("sysroot");
        let st_dir = dir.join("state");
        std::fs::create_dir_all(sys_root.join("sys/class/power_supply/BAT0")).unwrap();
        std::fs::create_dir_all(sys_root.join("sys/class/power_supply/ADP0")).unwrap();
        std::fs::create_dir_all(&st_dir).unwrap();
        let bat = sys_root.join("sys/class/power_supply/BAT0");
        let ac = sys_root.join("sys/class/power_supply/ADP0");
        std::fs::write(bat.join("type"), "Battery\n").unwrap();
        std::fs::write(bat.join("charge_control_end_threshold"), "100\n").unwrap();
        std::fs::write(bat.join("capacity"), "76\n").unwrap();
        std::fs::write(bat.join("status"), "Charging\n").unwrap();
        std::fs::write(ac.join("type"), "Mains\n").unwrap();
        std::fs::write(ac.join("online"), "1\n").unwrap();

        let sysfs = SysfsBackend::with_root(&sys_root);
        let dbus = MockDbusTransport::default();
        dbus.set_battery_threshold(100).await.unwrap();

        // Case 1: Active one-shot (100% charging on AC) -> preserves state, records saw_hundred.
        save_one_shot_charge_state(
            &st_dir,
            &asusius_core::config::OneShotChargeState {
                version: 1,
                restore_limit: 75,
                started_ts: 1000,
                saw_hundred: false,
            },
        )
        .unwrap();
        assert_eq!(
            step_one_shot_charge(&st_dir, &sysfs, &dbus, 1002, false).await,
            None
        );
        assert!(load_one_shot_charge_state(&st_dir).unwrap().saw_hundred);

        // Case 2: asusd wrongly snaps threshold back to 80 instead of 75 -> restored to 75 and cleared.
        dbus.set_battery_threshold(80).await.unwrap();
        assert_eq!(
            step_one_shot_charge(&st_dir, &sysfs, &dbus, 1005, false).await,
            Some(75)
        );
        assert_eq!(dbus.get_battery_threshold().await.unwrap(), 75);
        assert_eq!(load_one_shot_charge_state(&st_dir), None);

        // Case 3: Unplug AC while threshold still 100 -> restores 75 and clears state.
        dbus.set_battery_threshold(100).await.unwrap();
        save_one_shot_charge_state(
            &st_dir,
            &asusius_core::config::OneShotChargeState {
                version: 1,
                restore_limit: 75,
                started_ts: 2000,
                saw_hundred: true,
            },
        )
        .unwrap();
        std::fs::write(ac.join("online"), "0\n").unwrap();
        std::fs::write(bat.join("status"), "Discharging\n").unwrap();
        assert_eq!(
            step_one_shot_charge(&st_dir, &sysfs, &dbus, 2010, false).await,
            Some(75)
        );
        assert_eq!(dbus.get_battery_threshold().await.unwrap(), 75);
        assert_eq!(load_one_shot_charge_state(&st_dir), None);

        // Case 4: asusd already cleanly reverted to 75 -> clears state without extra write.
        dbus.set_battery_threshold(75).await.unwrap();
        save_one_shot_charge_state(
            &st_dir,
            &asusius_core::config::OneShotChargeState {
                version: 1,
                restore_limit: 75,
                started_ts: 3000,
                saw_hundred: true,
            },
        )
        .unwrap();
        assert_eq!(
            step_one_shot_charge(&st_dir, &sysfs, &dbus, 3010, false).await,
            None
        );
        assert_eq!(load_one_shot_charge_state(&st_dir), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ipc_set_profile_already_applied_updates_status_immediately() {
        let dir =
            std::env::temp_dir().join(format!("asusius-ipc-prof-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sys_root = dir.join("sysroot");
        let st_dir = dir.join("state");
        std::fs::create_dir_all(sys_root.join("sys/firmware/acpi")).unwrap();
        std::fs::create_dir_all(&st_dir).unwrap();
        std::fs::write(
            sys_root.join("sys/firmware/acpi/platform_profile"),
            "performance\n",
        )
        .unwrap();
        std::fs::write(
            sys_root.join("sys/firmware/acpi/platform_profile_choices"),
            "quiet balanced performance\n",
        )
        .unwrap();

        let sysfs = SysfsBackend::with_root(&sys_root);
        let cfg_path = dir.join("config.json");
        let hub = SubscriberHub::new();
        let mut sub_rx = hub.subscribe().await;
        let status = Arc::new(Mutex::new(DaemonStatus {
            running: true,
            profile: Some("balanced".into()),
            ..Default::default()
        }));
        let cfg = Arc::new(Mutex::new(AppConfig::default()));
        let wake = Arc::new(Notify::new());
        let router =
            DaemonRouter::new(sysfs, cfg_path, st_dir, hub, Arc::clone(&status), cfg, wake);

        let req = IpcRequest {
            v: 1,
            id: "test-1".into(),
            op: IpcOp::SetProfile,
            params: json!({ "profile": "performance", "already_applied": true }),
        };
        let resp = router.handle_request(req).await;
        assert!(resp.ok, "expected ok response: {resp:?}");
        // shared_status must reflect the new profile immediately without waiting for wake loop
        assert_eq!(status.lock().await.profile.as_deref(), Some("performance"));
        let raw_ev = sub_rx.try_recv().expect("ProfileChanged broadcast");
        let ev: IpcEvent = serde_json::from_str(&raw_ev).expect("valid IpcEvent JSON");
        assert_eq!(ev.event, IpcEventKind::ProfileChanged);
        assert_eq!(
            ev.data.get("profile").and_then(|v| v.as_str()),
            Some("performance")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
