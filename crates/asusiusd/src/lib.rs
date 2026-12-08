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
use std::time::{SystemTime, UNIX_EPOCH};

use asusius_core::analytics::summarize_samples;
use asusius_core::config::{config_dir, runtime_dir, state_dir, write_json_atomic, AppConfig};
use asusius_core::ipc::{IpcEvent, IpcEventKind, IpcOp, IpcRequest, IpcResponse};
use asusius_core::models::Profile;
use asusius_sys::culprits::detect_dgpu_culprits;
use asusius_sys::dbus::{DbusTransport, ZbusTransport};
use asusius_sys::nvml::DynamicNvml;
use asusius_sys::procs::ProcessWalker;
use asusius_sys::sysfs::{read_trimmed, SysfsBackend};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{watch, Mutex};

use crate::analytics_sampler::AnalyticsSampler;
use crate::game_mode::{GameModeController, GameModeTransition};
use crate::ipc_server::{bind_locked_ipc_socket, serve_client, IpcCommandHandler, SubscriberHub};
use crate::rgb::RgbRunner;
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
    pub updated_ts: f64,
}

impl DaemonStatus {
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
);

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
        let sig = (
            status.running,
            status.profile.clone(),
            status.active_scenario.clone(),
            status.game_mode_active,
            status.battery_threshold,
            status.dgpu_active,
        );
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
        updated_ts: now_s,
    }
}

pub struct DaemonRouter {
    pub sysfs: SysfsBackend,
    pub cfg_path: PathBuf,
    pub st_dir: PathBuf,
    pub hub: SubscriberHub,
    pub status: Arc<Mutex<DaemonStatus>>,
    pub cfg: Arc<Mutex<AppConfig>>,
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
                IpcOp::Reload => {
                    let loaded = AppConfig::load(Some(&self.cfg_path)).unwrap_or_default();
                    *self.cfg.lock().await = loaded;
                    IpcResponse::ok(req.id, json!({"reloaded": true}))
                }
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

    let cfg = Arc::new(Mutex::new(
        AppConfig::load(Some(cfg_path)).unwrap_or_default(),
    ));
    let hub = SubscriberHub::new();

    let dbus: Arc<dyn DbusTransport> = match ZbusTransport::system().await {
        Ok(z) => Arc::new(z),
        Err(_) => Arc::new(asusius_sys::dbus::MockDbusTransport::default()),
    };

    let mut gm = GameModeController::new(st_dir);
    let _ = gm.recover_on_startup(&sysfs, dbus.as_ref()).await;

    let mut rgb = RgbRunner::new(st_dir);
    let _ = rgb.recover_if_dirty(dbus.as_ref()).await;

    let mut analytics = AnalyticsSampler::new(st_dir);
    let mut scheduler = UpdateScheduler::load(st_dir);
    let mut tracker = StatusTracker::new(status_path, 15.0);
    let mut walker = ProcessWalker::new();

    let init_status = collect_status(&sysfs, None, false, gm.no_new_privs, true, now_unix_s());
    tracker.maybe_write(&init_status, true);
    let shared_status = Arc::new(Mutex::new(init_status));

    let router: Arc<dyn IpcCommandHandler> = Arc::new(DaemonRouter {
        sysfs: sysfs.clone(),
        cfg_path: cfg_path.to_path_buf(),
        st_dir: st_dir.to_path_buf(),
        hub: hub.clone(),
        status: shared_status.clone(),
        cfg: cfg.clone(),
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
    let sleep_task = tokio::spawn(async move {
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
    });

    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigint = signal(SignalKind::interrupt()).ok();
    let mut ext_rx = shutdown_rx;
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));

    loop {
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
                }
            }
            _ = tick.tick() => {
                let now = now_unix_s();
                let cur_cfg = cfg.lock().await.clone();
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
                let _ = rgb.step(&cur_cfg.effects, dbus.as_ref(), now).await;
                let _ = analytics.maybe_sample(&sysfs, &DynamicNvml, gm.active_scenario_id(), now);

                let metered = dbus.is_metered().await.unwrap_or(false);
                if scheduler.is_due(&cur_cfg.updates, now, metered) {
                    scheduler.record_run(now, false);
                    hub.broadcast(&IpcEvent::new(IpcEventKind::UpdatesChanged, now, json!({"due": true}))).await;
                }

                let cur_st = collect_status(
                    &sysfs,
                    gm.active_scenario_id(),
                    gm.is_active(),
                    gm.no_new_privs,
                    true,
                    now,
                );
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
                    let _ = rx.changed().await;
                    if *rx.borrow() { Some(()) } else { None }
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => break,
        }
    }

    accept_task.abort();
    sleep_task.abort();
    hub.broadcast(&IpcEvent::new(
        IpcEventKind::DaemonStopping,
        now_unix_s(),
        json!({}),
    ))
    .await;
    rgb.shutdown_clean();
    let _ = gm.restore_on_shutdown(&sysfs, dbus.as_ref()).await;
    let final_st = collect_status(&sysfs, None, false, gm.no_new_privs, false, now_unix_s());
    tracker.maybe_write(&final_st, true);
    let _ = std::fs::remove_file(&sock_path);
    Ok(())
}

pub fn default_paths() -> (PathBuf, PathBuf, PathBuf) {
    (config_dir().join("config.json"), runtime_dir(), state_dir())
}
