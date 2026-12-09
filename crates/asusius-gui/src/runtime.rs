// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Background `tokio` bridge for telemetry, process walking, daemon IPC, and async writes.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use asusius_core::config::runtime_dir;
use asusius_core::ipc::{IpcOp, IpcRequest, IpcResponse};
use asusius_core::models::Profile;
use asusius_sys::dbus::{DbusTransport, ZbusTransport};
use asusius_sys::procs::{ProcEntry, ProcessWalker};
use asusius_sys::sampler::{
    AppMemoryRow, AppMemoryTracker, FakeWorld, FakeWorldMode, MemHistory, MemHistorySlot,
    StaticSystemInfo, TelemetrySampler, TelemetrySnapshot,
};
use asusius_sys::sysfs::SysfsBackend;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DaemonEffectsInfo {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub effect: Option<String>,
    #[serde(default)]
    pub rgb: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub waiting: Option<String>,
    #[serde(default, rename = "override")]
    pub overridden: bool,
    #[serde(default)]
    pub backlight_off: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DaemonStatus {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub active_scenario: Option<String>,
    #[serde(default)]
    pub game_mode_active: bool,
    #[serde(default)]
    pub battery_threshold: Option<i64>,
    #[serde(default)]
    pub dgpu_active: bool,
    #[serde(default)]
    pub no_new_privs: bool,
    #[serde(default)]
    pub effects: DaemonEffectsInfo,
    #[serde(default)]
    pub updated_ts: f64,
}

#[derive(Debug, Clone)]
pub enum GuiCommand {
    SetProfile(Profile),
    SetChargeLimit(i64),
    SetKbdBrightness(u32),
    ReloadDaemon,
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum GuiEvent {
    StaticInfo(Box<StaticSystemInfo>),
    Telemetry(Box<TelemetrySnapshot>),
    Processes {
        procs: Vec<ProcEntry>,
        apps: Vec<AppMemoryRow>,
    },
    DaemonStatus(Box<DaemonStatus>),
    ActionOk(String),
    ActionErr(String),
}

pub struct GuiBackendHub {
    cmd_tx: async_channel::Sender<GuiCommand>,
    pub want_processes: Arc<AtomicBool>,
    pub want_vmstat: Arc<AtomicBool>,
    pub sample_hz: Arc<AtomicU8>,
    mem_history: Arc<std::sync::Mutex<MemHistory>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl GuiBackendHub {
    pub fn start(ev_tx: async_channel::Sender<GuiEvent>) -> Self {
        let (cmd_tx, cmd_rx) = async_channel::bounded::<GuiCommand>(64);
        let want_processes = Arc::new(AtomicBool::new(false));
        let want_vmstat = Arc::new(AtomicBool::new(false));
        let sample_hz = Arc::new(AtomicU8::new(1));
        let mem_history = Arc::new(std::sync::Mutex::new(MemHistory::default()));

        let wp = Arc::clone(&want_processes);
        let wv = Arc::clone(&want_vmstat);
        let hz = Arc::clone(&sample_hz);
        let mh = Arc::clone(&mem_history);

        let join = std::thread::Builder::new()
            .name("asusius-bg".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(run_bg_loop(ev_tx, cmd_rx, wp, wv, hz, mh));
            })
            .ok();

        Self {
            cmd_tx,
            want_processes,
            want_vmstat,
            sample_hz,
            mem_history,
            join,
        }
    }

    pub fn send(&self, cmd: GuiCommand) {
        let _ = self.cmd_tx.try_send(cmd);
    }

    pub fn set_page_demand(&self, want_procs: bool, want_vmstat: bool, sample_hz: u8) {
        self.want_processes.store(want_procs, Ordering::Relaxed);
        self.want_vmstat.store(want_vmstat, Ordering::Relaxed);
        self.sample_hz
            .store(sample_hz.clamp(1, 2), Ordering::Relaxed);
    }

    pub fn mem_history_snapshot(&self) -> Vec<MemHistorySlot> {
        self.mem_history
            .lock()
            .map(|h| h.items().iter().cloned().collect())
            .unwrap_or_default()
    }
}

impl Drop for GuiBackendHub {
    fn drop(&mut self) {
        let _ = self.cmd_tx.try_send(GuiCommand::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

async fn run_bg_loop(
    ev_tx: async_channel::Sender<GuiEvent>,
    cmd_rx: async_channel::Receiver<GuiCommand>,
    want_processes: Arc<AtomicBool>,
    want_vmstat: Arc<AtomicBool>,
    sample_hz: Arc<AtomicU8>,
    mem_history: Arc<std::sync::Mutex<MemHistory>>,
) {
    let sysfs = SysfsBackend::from_env();
    let use_fake_world = std::env::var_os("ASUSIUS_FAKE_WORLD").is_some();
    let mut fake_world = use_fake_world.then(|| FakeWorld::new(FakeWorldMode::Normal));
    let mut sampler = TelemetrySampler::new(sysfs.clone());
    let mut walker = ProcessWalker::new();
    let mut app_tracker =
        AppMemoryTracker::new(std::process::id(), Some(crate::theme::APP_ID.to_string()));

    let info = match &fake_world {
        Some(fw) => fw.static_info(),
        None => sampler.read_static_info(),
    };
    let _ = ev_tx.send(GuiEvent::StaticInfo(Box::new(info))).await;

    // Initial daemon status from status.json if available
    let status_path = runtime_dir().join("status.json");
    if let Ok(raw) = std::fs::read_to_string(&status_path) {
        if let Ok(st) = serde_json::from_str::<DaemonStatus>(&raw) {
            let _ = ev_tx.send(GuiEvent::DaemonStatus(Box::new(st))).await;
        }
    }

    let dbus_opt = ZbusTransport::system().await.ok();
    let sock_path = runtime_dir().join("ipc.sock");

    let mut tick_count: u64 = 0;
    let mut ipc_backoff_until: f64 = 0.0;
    let mut ipc_backoff_s: f64 = 0.5;
    let mut last_proc_poll: f64 = 0.0;

    loop {
        let hz = sample_hz.load(Ordering::Relaxed).max(1);
        let sleep_dur = Duration::from_millis(if hz >= 2 { 500 } else { 1000 });

        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Ok(cmd) = cmd else { break; };
                if matches!(cmd, GuiCommand::Shutdown) {
                    break;
                }
                handle_command(&cmd, &sysfs, dbus_opt.as_ref(), &sock_path, &ev_tx).await;
            }
            _ = tokio::time::sleep(sleep_dur) => {
                tick_count = tick_count.saturating_add(1);
                let now = now_s();
                let vmstat = want_vmstat.load(Ordering::Relaxed);
                let snap = match &mut fake_world {
                    Some(fw) => fw.advance(now),
                    None => sampler.sample(now, vmstat, tick_count % 2 == 1),
                };
                if hz == 1 || tick_count.is_multiple_of(2) {
                    if let Ok(mut mh) = mem_history.lock() {
                        mh.push(MemHistorySlot {
                            ts: snap.ts,
                            used_bytes: snap.mem.used_bytes,
                            cached_bytes: snap.mem.cached_bytes,
                            swap_used_bytes: snap.mem.swap_used_bytes,
                            psi_some: snap.mem.psi_some_avg10,
                            swap_in_s: snap.mem.swap_in_pages_s,
                            swap_out_s: snap.mem.swap_out_pages_s,
                        });
                    }
                }
                let _ = ev_tx.try_send(GuiEvent::Telemetry(Box::new(snap)));

                if want_processes.load(Ordering::Relaxed) && (now - last_proc_poll) >= 2.0 {
                    last_proc_poll = now;
                    let procs = walker.walk(sysfs.root(), now);
                    app_tracker.observe(&procs);
                    let apps = app_tracker.rows().to_vec();
                    let _ = ev_tx.try_send(GuiEvent::Processes { procs, apps });
                }

                // Poll daemon status via ipc.sock with backoff or fallback status.json every ~2s
                if tick_count.is_multiple_of(2) {
                    if now >= ipc_backoff_until && sock_path.exists() {
                        match query_daemon_status(&sock_path).await {
                            Ok(st) => {
                                ipc_backoff_s = 0.5;
                                let _ = ev_tx.try_send(GuiEvent::DaemonStatus(Box::new(st)));
                                continue;
                            }
                            Err(_) => {
                                ipc_backoff_until = now + ipc_backoff_s;
                                ipc_backoff_s = (ipc_backoff_s * 2.0).min(8.0);
                            }
                        }
                    }
                    if let Ok(raw) = std::fs::read_to_string(&status_path) {
                        if let Ok(st) = serde_json::from_str::<DaemonStatus>(&raw) {
                            let _ = ev_tx.try_send(GuiEvent::DaemonStatus(Box::new(st)));
                        }
                    }
                }
            }
        }
    }
}

async fn query_daemon_status(sock_path: &std::path::Path) -> Result<DaemonStatus, String> {
    let stream = tokio::time::timeout(Duration::from_millis(250), UnixStream::connect(sock_path))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| e.to_string())?;
    let (rd, mut wr) = stream.into_split();
    let req = IpcRequest {
        v: 1,
        id: "gui-status".into(),
        op: IpcOp::Status,
        params: serde_json::json!({}),
    };
    let line = format!("{}\n", serde_json::to_string(&req).unwrap_or_default());
    wr.write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    wr.flush().await.map_err(|e| e.to_string())?;

    let mut lines = BufReader::new(rd).lines();
    let first = tokio::time::timeout(Duration::from_millis(250), lines.next_line())
        .await
        .map_err(|_| "read timeout".to_string())?
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "eof".to_string())?;
    let resp: IpcResponse = serde_json::from_str(&first).map_err(|e| e.to_string())?;
    if !resp.ok {
        return Err(resp
            .error
            .map(|e| e.message)
            .unwrap_or_else(|| "ipc error".into()));
    }
    let data = resp
        .data
        .ok_or_else(|| "missing status payload".to_string())?;
    serde_json::from_value::<DaemonStatus>(data).map_err(|e| e.to_string())
}

async fn handle_command(
    cmd: &GuiCommand,
    sysfs: &SysfsBackend,
    dbus: Option<&ZbusTransport>,
    sock_path: &std::path::Path,
    ev_tx: &async_channel::Sender<GuiEvent>,
) {
    match cmd {
        GuiCommand::SetProfile(p) => {
            let res = if let Some(d) = dbus {
                d.set_profile(*p).await.map(|_| ())
            } else {
                sysfs.set_profile(*p)
            };
            match res {
                Ok(()) => {
                    let _ = ev_tx
                        .send(GuiEvent::ActionOk(format!(
                            "Profile set to {}",
                            p.cli_name()
                        )))
                        .await;
                }
                Err(e) => {
                    let _ = ev_tx.send(GuiEvent::ActionErr(e.to_string())).await;
                }
            }
        }
        GuiCommand::SetChargeLimit(pct) => {
            let res = if let Some(d) = dbus {
                d.set_battery_threshold(*pct).await
            } else {
                sysfs.set_battery_threshold(*pct)
            };
            match res {
                Ok(()) => {
                    let _ = ev_tx
                        .send(GuiEvent::ActionOk(format!("Charge limit set to {pct}%")))
                        .await;
                }
                Err(e) => {
                    let _ = ev_tx.send(GuiEvent::ActionErr(e.to_string())).await;
                }
            }
        }
        GuiCommand::SetKbdBrightness(lvl) => {
            let res = if let Some(d) = dbus {
                d.set_kbd_brightness(*lvl).await
            } else {
                sysfs.set_kbd_brightness(*lvl)
            };
            match res {
                Ok(()) => {
                    let _ = ev_tx
                        .send(GuiEvent::ActionOk(format!(
                            "Keyboard brightness set to {lvl}"
                        )))
                        .await;
                }
                Err(e) => {
                    let _ = ev_tx.send(GuiEvent::ActionErr(e.to_string())).await;
                }
            }
        }
        GuiCommand::ReloadDaemon => {
            if sock_path.exists() {
                if let Ok(mut s) = UnixStream::connect(sock_path).await {
                    let req = IpcRequest {
                        v: 1,
                        id: "gui-reload".into(),
                        op: IpcOp::Reload,
                        params: serde_json::json!({}),
                    };
                    if let Ok(txt) = serde_json::to_string(&req) {
                        let _ = s.write_all(format!("{txt}\n").as_bytes()).await;
                    }
                }
            }
        }
        GuiCommand::Shutdown => {}
    }
}
