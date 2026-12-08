// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

pub mod analytics_sampler;
pub mod game_mode;
pub mod ipc_server;
pub mod rgb;
pub mod scheduler;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use asusius_core::analytics::summarize_samples;
use asusius_core::config::{config_dir, runtime_dir, state_dir, write_json_atomic, AppConfig};
use asusius_core::ipc::{IpcEvent, IpcEventKind, IpcOp, IpcRequest, IpcResponse};
use asusius_core::models::Profile;
use asusius_sys::culprits::detect_dgpu_culprits;
use asusius_sys::dbus::{DbusTransport, ZbusTransport};
use asusius_sys::nvml::DynamicNvml;
use asusius_sys::procs::ProcessWalker;
use asusius_sys::subproc::local_minutes_of_day;
use asusius_sys::sysfs::{read_trimmed, SysfsBackend};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{watch, Mutex, Notify};

use crate::analytics_sampler::AnalyticsSampler;
use crate::game_mode::{GameModeController, GameModeTransition};
use crate::ipc_server::{bind_locked_ipc_socket, serve_client, IpcCommandHandler, SubscriberHub};
use crate::rgb::{effect_max_fps, EffectsStatus, RgbInputs, RgbRunner};
use crate::scheduler::UpdateScheduler;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: u32,
    pub version: String,
    pub profile: Option<String>,
    pub active_scenario: Option<String>,
    pub game_mode_active: bool,
    pub battery_threshold: Option<i64>,
    pub dgpu_active: bool,
    pub no_new_privs: bool,
    #[serde(default)]
    pub effects: EffectsStatus,
    pub updated_ts: f64,
}

impl DaemonStatus {
    pub fn with_effects(mut self, effects: EffectsStatus) -> Self {
        self.effects = effects;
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

type StatusSig = (
    bool,
    Option<String>,
    Option<String>,
    bool,
    Option<i64>,
    bool,
    bool,
    Option<String>,
    Option<String>,
    bool,
);

fn status_sig(s: &DaemonStatus) -> StatusSig {
    (
        s.running,
        s.profile.clone(),
        s.active_scenario.clone(),
        s.game_mode_active,
        s.battery_threshold,
        s.dgpu_active,
        s.effects.running,
        s.effects.effect.clone(),
        s.effects.error.clone(),
        s.effects.backlight_off,
    )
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
        if (force || self.last_sig.as_ref() != Some(&sig) || due)
            && write_json_atomic(&self.path, status, false).is_ok()
        {
            self.last_sig = Some(sig);
            self.last_written_ts = status.updated_ts;
            return true;
        }
        false
    }
}

/// Metadata (`mtime`, `len`) watcher for hot-reloading `config.json` without restarts.
pub struct ConfigWatcher {
    path: PathBuf,
    last_mtime: Option<SystemTime>,
    last_len: Option<u64>,
}

impl ConfigWatcher {
    pub fn new(path: PathBuf) -> Self {
        let (last_mtime, last_len) = Self::stat(&path);
        Self {
            path,
            last_mtime,
            last_len,
        }
    }

    fn stat(path: &Path) -> (Option<SystemTime>, Option<u64>) {
        match std::fs::metadata(path) {
            Ok(m) => (m.modified().ok(), Some(m.len())),
            Err(_) => (None, None),
        }
    }

    pub fn poll_if_changed(&mut self, current: &AppConfig) -> Option<AppConfig> {
        let (mtime, len) = Self::stat(&self.path);
        if mtime == self.last_mtime && len == self.last_len {
            return None;
        }
        self.last_mtime = mtime;
        self.last_len = len;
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
        game_mode_active,
        battery_threshold: sysfs.get_battery_threshold().ok(),
        dgpu_active,
        no_new_privs,
        effects: EffectsStatus::default(),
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

pub struct DaemonRouter {
    pub sysfs: SysfsBackend,
    pub cfg_path: PathBuf,
    pub st_dir: PathBuf,
    pub hub: SubscriberHub,
    pub status: Arc<Mutex<DaemonStatus>>,
    pub cfg: Arc<Mutex<AppConfig>>,
    pub wake_notify: Arc<Notify>,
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
                    if let Err(e) = self.sysfs.set_profile(prof) {
                        return IpcResponse::err(req.id, "backend", e.to_string());
                    }
                    self.wake_notify.notify_one();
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
                    if let Err(e) = self.sysfs.set_profile(sc.profile) {
                        return IpcResponse::err(req.id, "backend", e.to_string());
                    }
                    self.wake_notify.notify_one();
                    let ev = IpcEvent::new(
                        IpcEventKind::ScenarioChanged,
                        now_unix_s(),
                        json!({"scenario": sc.id, "profile": sc.profile.as_str()}),
                    );
                    self.hub.broadcast(&ev).await;
                    IpcResponse::ok(
                        req.id,
                        json!({"ok": true, "scenario": sc.id, "profile": sc.profile.as_str()}),
                    )
                }
                IpcOp::GetCulprits => {
                    let rep = detect_dgpu_culprits(&self.sysfs);
                    IpcResponse::ok(req.id, serde_json::to_value(rep).unwrap_or_default())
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
    let cfg = Arc::new(Mutex::new(init_cfg));
    let mut cfg_watcher = ConfigWatcher::new(cfg_path.to_path_buf());
    let hub = SubscriberHub::new();
    let wake_notify = Arc::new(Notify::new());

    let dbus: Arc<dyn DbusTransport> = if sysfs.is_fake() {
        Arc::new(asusius_sys::dbus::MockDbusTransport::default())
    } else {
        match ZbusTransport::system().await {
            Ok(z) => Arc::new(z),
            Err(e) => {
                eprintln!(
                    "asusiusd: system D-Bus unavailable ({e}); falling back to mock transport"
                );
                Arc::new(asusius_sys::dbus::MockDbusTransport::default())
            }
        }
    };

    let mut gm = GameModeController::new(st_dir);
    let _ = gm.recover_on_startup(&sysfs, dbus.as_ref()).await;

    let mut rgb = RgbRunner::new(st_dir);
    let _ = rgb.recover_if_dirty(dbus.as_ref()).await;

    let mut analytics = AnalyticsSampler::new(st_dir);
    let mut scheduler = UpdateScheduler::load(st_dir);
    let mut tracker = StatusTracker::new(status_path, 5.0);
    let mut walker = ProcessWalker::new();
    let mut cpu_sampler = CpuTotalSampler::new();
    let allow_subproc = !sysfs.is_fake();

    let init_status = collect_status(&sysfs, None, false, gm.no_new_privs, true, now_unix_s())
        .with_effects(rgb.status().clone());
    tracker.maybe_write(&init_status, true);
    let shared_status = Arc::new(Mutex::new(init_status));

    let router: Arc<dyn IpcCommandHandler> = Arc::new(DaemonRouter {
        sysfs: sysfs.clone(),
        cfg_path: cfg_path.to_path_buf(),
        st_dir: st_dir.to_path_buf(),
        hub: hub.clone(),
        status: shared_status.clone(),
        cfg: cfg.clone(),
        wake_notify: wake_notify.clone(),
    });

    let accept_hub = hub.clone();
    let accept_router = router.clone();
    let accept_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let h = accept_hub.clone();
            let r = accept_router.clone();
            tokio::spawn(serve_client(stream, h, r));
        }
    });

    let (sleep_tx, mut sleep_rx) = tokio::sync::mpsc::channel::<bool>(4);
    let sleep_task = if !sysfs.is_fake() {
        Some(tokio::spawn(async move {
            use futures_util::StreamExt;
            if let Ok(conn) = zbus::Connection::system().await {
                if let Ok(proxy) = zbus::Proxy::new(
                    &conn,
                    "org.freedesktop.login1",
                    "/org/freedesktop/login1",
                    "org.freedesktop.login1.Manager",
                )
                .await
                {
                    if let Ok(mut stream) = proxy.receive_signal("PrepareForSleep").await {
                        while let Some(msg) = stream.next().await {
                            if let Ok(going) = msg.body().deserialize::<bool>() {
                                if sleep_tx.send(going).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }))
    } else {
        None
    };

    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigint = signal(SignalKind::interrupt()).ok();
    let mut sighup = signal(SignalKind::hangup()).ok();
    let mut ext_rx = shutdown_rx;
    let mut house_tick = tokio::time::interval(Duration::from_secs(1));
    let mut last_fx_status = rgb.status().clone();
    let mut prev_cfg_snapshot = cfg.lock().await.clone();

    loop {
        let rgb_active = {
            let g = cfg.lock().await;
            let has_fx = g
                .effects
                .active
                .as_deref()
                .is_some_and(|s| !s.is_empty() && s != "off");
            if has_fx || rgb.is_flash_active(now_unix_s()) {
                let ms = (1000.0 / effect_max_fps(&g.effects))
                    .round()
                    .clamp(16.0, 1000.0) as u64;
                Some(Duration::from_millis(ms))
            } else {
                None
            }
        };

        tokio::select! {
            Some(going) = sleep_rx.recv() => {
                if going {
                    let tr = gm.handle_prepare_for_sleep(true, &sysfs, dbus.as_ref()).await;
                    if matches!(tr, GameModeTransition::Restored(_)) {
                        hub.broadcast(&IpcEvent::new(
                            IpcEventKind::ScenarioChanged,
                            now_unix_s(),
                            json!({"active": false, "reason": "prepare_for_sleep"}),
                        )).await;
                    }
                } else {
                    rgb.invalidate_cache();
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
                    *cfg.lock().await = loaded.clone();
                    let _ = cfg_watcher.poll_if_changed(&loaded);
                } else if let Some(reloaded) = cfg_watcher.poll_if_changed(&prev) {
                    prev_cfg_snapshot = reloaded.clone();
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
                let mut cur_st = collect_status(
                    &sysfs,
                    gm.active_scenario_id(),
                    gm.is_active(),
                    gm.no_new_privs,
                    true,
                    now,
                );
                let inputs = collect_rgb_inputs(&sysfs, dbus.as_ref(), &cur_cfg, &cur_st, now, &mut cpu_sampler).await;
                let _ = rgb.step_with_inputs(&cur_cfg.effects, dbus.as_ref(), Some(&sysfs), &inputs, now, allow_subproc).await;
                let fx = rgb.status().clone();
                if fx != last_fx_status {
                    last_fx_status = fx.clone();
                    hub.broadcast(&IpcEvent::new(
                        IpcEventKind::EffectsChanged,
                        now,
                        serde_json::to_value(&fx).unwrap_or_default(),
                    )).await;
                }
                cur_st.effects = fx;
                let changed = tracker.maybe_write(&cur_st, false);
                *shared_status.lock().await = cur_st;
                if changed {
                    hub.broadcast(&IpcEvent::new(IpcEventKind::StateUpdated, now, json!({"running": true}))).await;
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
                let mut cur_st = shared_status.lock().await.clone();
                let inputs = collect_rgb_inputs(&sysfs, dbus.as_ref(), &cur_cfg, &cur_st, now, &mut cpu_sampler).await;
                let _ = rgb.step_with_inputs(&cur_cfg.effects, dbus.as_ref(), Some(&sysfs), &inputs, now, allow_subproc).await;
                let fx = rgb.status().clone();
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
            _ = house_tick.tick() => {
                let now = now_unix_s();
                let cur_prev = cfg.lock().await.clone();
                if let Some(reloaded) = cfg_watcher.poll_if_changed(&cur_prev) {
                    *cfg.lock().await = reloaded;
                    rgb.invalidate_cache();
                }
                let cur_cfg = cfg.lock().await.clone();
                if cur_cfg.effects != prev_cfg_snapshot.effects {
                    prev_cfg_snapshot = cur_cfg.clone();
                    rgb.invalidate_cache();
                }
                let scens = cur_cfg.all_scenarios();
                let procs = if cur_cfg.game_mode.enabled {
                    walker.walk(sysfs.root(), now)
                } else {
                    Vec::new()
                };
                let tr = gm.step(
                    &cur_cfg.game_mode,
                    &scens,
                    &procs,
                    &sysfs,
                    dbus.as_ref(),
                    now,
                ).await;
                if matches!(tr, GameModeTransition::Activated(_) | GameModeTransition::Restored(_)) {
                    let ev = IpcEvent::new(
                        IpcEventKind::ScenarioChanged,
                        now,
                        json!({"active": gm.is_active(), "scenario": gm.active_scenario_id()}),
                    );
                    hub.broadcast(&ev).await;
                }

                let mut cur_st = collect_status(
                    &sysfs,
                    gm.active_scenario_id(),
                    gm.is_active(),
                    gm.no_new_privs,
                    true,
                    now,
                );
                let inputs = collect_rgb_inputs(&sysfs, dbus.as_ref(), &cur_cfg, &cur_st, now, &mut cpu_sampler).await;
                let _ = rgb.step_with_inputs(&cur_cfg.effects, dbus.as_ref(), Some(&sysfs), &inputs, now, allow_subproc).await;
                let fx = rgb.status().clone();
                if fx != last_fx_status {
                    last_fx_status = fx.clone();
                    hub.broadcast(&IpcEvent::new(
                        IpcEventKind::EffectsChanged,
                        now,
                        serde_json::to_value(&fx).unwrap_or_default(),
                    )).await;
                }
                cur_st.effects = fx;

                let _ = analytics.maybe_sample(&sysfs, &DynamicNvml, gm.active_scenario_id(), now);

                if scheduler.is_due_time_only(&cur_cfg.updates, now) {
                    let metered = dbus.is_metered().await.unwrap_or(false);
                    if scheduler.is_due(&cur_cfg.updates, now, metered) {
                        scheduler.record_run(now, false);
                        hub.broadcast(&IpcEvent::new(IpcEventKind::UpdatesChanged, now, json!({"due": true}))).await;
                    }
                }

                let changed = tracker.maybe_write(&cur_st, false);
                *shared_status.lock().await = cur_st;
                if changed {
                    hub.broadcast(&IpcEvent::new(IpcEventKind::StateUpdated, now, json!({"running": true}))).await;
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
    if let Some(t) = sleep_task {
        t.abort();
    }
    hub.broadcast(&IpcEvent::new(
        IpcEventKind::DaemonStopping,
        now_unix_s(),
        json!({}),
    ))
    .await;
    rgb.shutdown_and_restore(dbus.as_ref()).await;
    let _ = gm.restore_on_shutdown(&sysfs, dbus.as_ref()).await;
    let final_st = collect_status(&sysfs, None, false, gm.no_new_privs, false, now_unix_s());
    tracker.maybe_write(&final_st, true);
    let _ = std::fs::remove_file(&sock_path);
    Ok(())
}

async fn collect_rgb_inputs(
    sysfs: &SysfsBackend,
    dbus: &dyn DbusTransport,
    cfg: &AppConfig,
    cur_st: &DaemonStatus,
    now_s: f64,
    cpu_sampler: &mut CpuTotalSampler,
) -> RgbInputs {
    let active = cfg.effects.active.as_deref().unwrap_or("off");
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
        let src = crate::rgb::param_get(&cfg.effects, "temperature", "source")
            .and_then(|v| v.as_str())
            .unwrap_or("max");
        if src != "cpu" && cur_st.dgpu_active && !sysfs.is_fake() {
            if let Some(dev) = sysfs
                .display_devices()
                .into_iter()
                .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"))
            {
                use asusius_sys::nvml::NvmlProvider;
                if let Some(snap) = DynamicNvml.query_active(&dev.addr) {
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

pub fn default_paths() -> (PathBuf, PathBuf, PathBuf) {
    (config_dir().join("config.json"), runtime_dir(), state_dir())
}
