// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Background `tokio` bridge for telemetry, process walking, daemon IPC, systemd,
//! UPower, Mutter display, disk space scanning, updates, and async hardware writes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use asusius_core::analytics::{summarize_samples, AnalyticsSummary};
use asusius_core::config::{config_path, runtime_dir, state_dir, write_json_atomic, AppConfig};
use asusius_core::ipc::{IpcOp, IpcRequest, IpcResponse};
use asusius_core::models::{
    CapStatus, Capability, ChangelogEntry, FanCurve, FirmwareAttribute, GpuMode, GpuStatus,
    KbdEffect, KbdRgbState, PowerLimit, Profile, RepoProbeResult, UpdateItem,
};
use asusius_core::quirks::DmiInfo;
use asusius_sys::apt_preflight::{
    discover_apt_origins, probe_origins, ProxyConfig, DEFAULT_PREFLIGHT_TIMEOUT,
};
use asusius_sys::culprits::{detect_dgpu_culprits_with, DgpuCulpritReport};
use asusius_sys::dbus::{DbusTransport, ZbusTransport};
use asusius_sys::disk::{scan_disk, DiskScanResult};
use asusius_sys::display::{
    select_refresh_mode, DisplayConfigBackend, DisplayState, FakeDisplayConfig, MutterDisplayConfig,
};
use asusius_sys::nvml::NoopNvml;
use asusius_sys::procs::{ProcEntry, ProcessWalker};
use asusius_sys::sampler::{
    AppMemoryRow, AppMemoryTracker, FakeWorld, FakeWorldMode, MemHistory, MemHistorySlot,
    StaticSystemInfo, TelemetrySampler, TelemetrySnapshot,
};
use asusius_sys::services::{
    FakeServicesBackend, ServiceAction, ServiceDetails, ServiceScope, ServiceUnit, ServicesBackend,
    SystemdDbusServices,
};
use asusius_sys::sysfs::{write_via_helper_async, BatteryHealthSummary, SysfsBackend};
use asusius_sys::updates_runner::{
    default_updates_history_path, diff_package_versions, ApplySelection, FakeUpdatesRunner,
    SystemUpdatesRunner, UpdateProgress, UpdateRunRecord, UpdatesHistoryStore, UpdatesReport,
    UpdatesRunner, VersionDiff,
};
use asusius_sys::upower::{
    FakeUPower, HistoryPoint, HistoryRange, LocalVoltageStore, PowerDevice, PowerHistorySeries,
    UPowerBackend, UPowerDbus,
};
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
    OneShotFullCharge,
    SetKbdBrightness(u32),
    SetKbdEffect(KbdEffect),
    FetchKbdState,
    ReloadDaemon,
    ControlAsusiusd(ServiceAction),
    FetchDaemonActivity,
    SaveAppConfig {
        config: AppConfig,
        reload_daemon: bool,
    },
    SignalProcess {
        pid: u32,
        force_kill: bool,
    },
    FetchServices(ServiceScope),
    ServiceAction {
        scope: ServiceScope,
        unit: ServiceUnit,
        action: ServiceAction,
    },
    FetchServiceDetails(ServiceUnit),
    FetchDgpuCulprits,
    StartDiskScan(PathBuf),
    CancelDiskScan,
    FetchDisplayState,
    ApplyDisplayRefresh {
        state: DisplayState,
        connector: String,
        hz: f64,
    },
    FetchUPowerHistory(HistoryRange),
    FetchBatteryAnalytics,
    FetchGpuStatus,
    SetGpuMode(GpuMode),
    FetchFanCurves(Profile),
    SetFanCurve {
        profile: Profile,
        curve: FanCurve,
    },
    ResetFanCurves(Profile),
    FetchPowerAndFirmware,
    SetPowerLimit {
        name: String,
        value: i64,
    },
    SetPlatformAttr {
        name: String,
        value: i64,
    },
    ApplyScenario(String),
    RestoreScenario,
    CheckUpdates,
    ProbeAptRepos,
    FetchChangelog(UpdateItem),
    ApplyUpdates {
        report: UpdatesReport,
        selection: ApplySelection,
    },
    FetchUpdateHistory,
    FetchCapabilities,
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
    ServicesLoaded {
        scope: ServiceScope,
        units: Result<Vec<ServiceUnit>, String>,
    },
    ServiceDetailsLoaded {
        name: String,
        details: ServiceDetails,
    },
    DgpuCulpritsLoaded(Box<DgpuCulpritReport>),
    DiskScanDone(Result<DiskScanResult, String>),
    DisplayStateLoaded(Result<DisplayState, String>),
    UPowerLoaded {
        devices: Vec<PowerDevice>,
        series: PowerHistorySeries,
        range: HistoryRange,
        err: Option<String>,
    },
    BatteryAnalyticsLoaded {
        health: Box<BatteryHealthSummary>,
        summary: Box<AnalyticsSummary>,
    },
    GpuStatusLoaded(Result<GpuStatus, String>),
    FanCurvesLoaded {
        profile: Profile,
        curves: Result<Vec<FanCurve>, String>,
    },
    PowerAndFirmwareLoaded {
        limits: Vec<PowerLimit>,
        attrs: Vec<FirmwareAttribute>,
        config: Box<AppConfig>,
    },
    KbdStateLoaded {
        brightness: (u32, u32),
        rgb: Option<KbdRgbState>,
        config: Box<AppConfig>,
    },
    DaemonActivityLoaded(Vec<String>),
    UpdatesChecked(Result<UpdatesReport, String>),
    PreflightDone(Vec<RepoProbeResult>),
    ChangelogLoaded(Result<ChangelogEntry, String>),
    UpdateProgress(UpdateProgress),
    UpdatesApplied {
        diffs: Vec<VersionDiff>,
        ok: bool,
        summary: String,
    },
    UpdateHistoryLoaded(Vec<UpdateRunRecord>),
    CapabilitiesLoaded {
        dmi: DmiInfo,
        caps: BTreeMap<Capability, CapStatus>,
    },
    ActionOk(String),
    ActionErr(String),
}

pub struct GuiBackendHub {
    cmd_tx: async_channel::Sender<GuiCommand>,
    pub want_processes: Arc<AtomicBool>,
    pub want_vmstat: Arc<AtomicBool>,
    pub sample_hz: Arc<AtomicU8>,
    disk_scan_cancel: Arc<AtomicBool>,
    mem_history: Arc<std::sync::Mutex<MemHistory>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl GuiBackendHub {
    pub fn start(ev_tx: async_channel::Sender<GuiEvent>) -> Self {
        let (cmd_tx, cmd_rx) = async_channel::bounded::<GuiCommand>(128);
        let want_processes = Arc::new(AtomicBool::new(false));
        let want_vmstat = Arc::new(AtomicBool::new(false));
        let sample_hz = Arc::new(AtomicU8::new(1));
        let disk_scan_cancel = Arc::new(AtomicBool::new(false));
        let mem_history = Arc::new(std::sync::Mutex::new(MemHistory::default()));

        let wp = Arc::clone(&want_processes);
        let wv = Arc::clone(&want_vmstat);
        let hz = Arc::clone(&sample_hz);
        let dsc = Arc::clone(&disk_scan_cancel);
        let mh = Arc::clone(&mem_history);

        let join = std::thread::Builder::new()
            .name("asusius-bg".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(run_bg_loop(ev_tx, cmd_rx, wp, wv, hz, dsc, mh));
            })
            .ok();

        Self {
            cmd_tx,
            want_processes,
            want_vmstat,
            sample_hz,
            disk_scan_cancel,
            mem_history,
            join,
        }
    }

    pub fn send(&self, cmd: GuiCommand) {
        if matches!(cmd, GuiCommand::CancelDiskScan) {
            self.disk_scan_cancel.store(true, Ordering::SeqCst);
        }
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
        self.disk_scan_cancel.store(true, Ordering::SeqCst);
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

/// Safe signal validation helper exposed for tests: never permits PID 0, PID 1, or self.
pub fn validate_signal_target(pid: u32, self_pid: u32) -> std::result::Result<(), String> {
    if pid <= 1 {
        return Err("Refusing to signal kernel init / PID 0".into());
    }
    if pid == self_pid {
        return Err("Refusing to signal Asusius itself".into());
    }
    Ok(())
}

struct BackendCtx {
    sysfs: SysfsBackend,
    dbus: tokio::sync::OnceCell<Option<ZbusTransport>>,
    sock_path: PathBuf,
    use_fake_world: bool,
    services_real: SystemdDbusServices,
    services_fake: FakeServicesBackend,
    display_real: MutterDisplayConfig,
    display_fake: FakeDisplayConfig,
    upower_real: UPowerDbus,
    upower_fake: FakeUPower,
    updates_real: SystemUpdatesRunner,
    updates_fake: FakeUpdatesRunner,
    disk_scan_cancel: Arc<AtomicBool>,
}

impl BackendCtx {
    async fn dbus(&self) -> Option<&ZbusTransport> {
        if self.use_fake_world {
            return None;
        }
        self.dbus
            .get_or_init(|| async { ZbusTransport::system().await.ok() })
            .await
            .as_ref()
    }
}

async fn run_bg_loop(
    ev_tx: async_channel::Sender<GuiEvent>,
    cmd_rx: async_channel::Receiver<GuiCommand>,
    want_processes: Arc<AtomicBool>,
    want_vmstat: Arc<AtomicBool>,
    sample_hz: Arc<AtomicU8>,
    disk_scan_cancel: Arc<AtomicBool>,
    mem_history: Arc<std::sync::Mutex<MemHistory>>,
) {
    let sysfs = SysfsBackend::from_env();
    let use_fake_world = std::env::var_os("ASUSIUS_FAKE_WORLD").is_some();
    let mut fake_world = use_fake_world.then(|| FakeWorld::new(FakeWorldMode::Normal));
    let mut sampler = TelemetrySampler::with_nvml(sysfs.clone(), Box::new(NoopNvml), None);
    let mut walker = ProcessWalker::new();
    let mut app_tracker =
        AppMemoryTracker::new(std::process::id(), Some(crate::theme::APP_ID.to_string()));

    let info = match &fake_world {
        Some(fw) => fw.static_info(),
        None => sampler.read_static_info(),
    };
    let _ = ev_tx.send(GuiEvent::StaticInfo(Box::new(info))).await;

    let status_path = runtime_dir().join("status.json");
    if let Ok(raw) = std::fs::read_to_string(&status_path) {
        if let Ok(st) = serde_json::from_str::<DaemonStatus>(&raw) {
            let _ = ev_tx.send(GuiEvent::DaemonStatus(Box::new(st))).await;
        }
    }

    let sock_path = runtime_dir().join("ipc.sock");
    let ctx = BackendCtx {
        services_real: SystemdDbusServices::with_sysfs_root(sysfs.root().to_path_buf()),
        services_fake: FakeServicesBackend::default(),
        display_real: MutterDisplayConfig,
        display_fake: FakeDisplayConfig::default(),
        upower_real: UPowerDbus,
        upower_fake: FakeUPower::default(),
        updates_real: SystemUpdatesRunner::default(),
        updates_fake: FakeUpdatesRunner::default(),
        sysfs: sysfs.clone(),
        dbus: tokio::sync::OnceCell::new(),
        sock_path: sock_path.clone(),
        use_fake_world,
        disk_scan_cancel,
    };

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
                handle_command(cmd, &ctx, &ev_tx).await;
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
                    let procs = if ctx.use_fake_world && !ctx.sysfs.is_fake() {
                        vec![
                            ProcEntry {
                                pid: 1001,
                                ppid: 1,
                                start: 100,
                                name: "asusiusd".into(),
                                cmdline: "asusiusd".into(),
                                uid: Some(1000),
                                rss_bytes: 7 * 1024 * 1024,
                                cpu_pct: 0.1,
                                state: 'S',
                                threads: 2,
                                swap_bytes: Some(0),
                                io_read_bytes: Some(4096),
                                io_write_bytes: Some(0),
                                app: Some("Asusius Daemon".into()),
                                unit: Some("asusiusd.service".into()),
                                kthread: false,
                            },
                            ProcEntry {
                                pid: 1002,
                                ppid: 1,
                                start: 110,
                                name: "gnome-shell".into(),
                                cmdline: "/usr/bin/gnome-shell".into(),
                                uid: Some(1000),
                                rss_bytes: 180 * 1024 * 1024,
                                cpu_pct: 3.2,
                                state: 'S',
                                threads: 8,
                                swap_bytes: Some(0),
                                io_read_bytes: Some(0),
                                io_write_bytes: Some(0),
                                app: Some("GNOME Shell".into()),
                                unit: Some("org.gnome.Shell@wayland.service".into()),
                                kthread: false,
                            },
                            ProcEntry {
                                pid: 1003,
                                ppid: 1002,
                                start: 120,
                                name: "firefox".into(),
                                cmdline: "/usr/lib/firefox/firefox".into(),
                                uid: Some(1000),
                                rss_bytes: 340 * 1024 * 1024,
                                cpu_pct: 2.1,
                                state: 'S',
                                threads: 16,
                                swap_bytes: Some(0),
                                io_read_bytes: Some(0),
                                io_write_bytes: Some(0),
                                app: Some("Firefox".into()),
                                unit: Some("app-firefox.scope".into()),
                                kthread: false,
                            },
                            ProcEntry {
                                pid: 1004,
                                ppid: 1002,
                                start: 130,
                                name: "code".into(),
                                cmdline: "/usr/share/code/code".into(),
                                uid: Some(1000),
                                rss_bytes: 290 * 1024 * 1024,
                                cpu_pct: 1.4,
                                state: 'S',
                                threads: 12,
                                swap_bytes: Some(0),
                                io_read_bytes: Some(0),
                                io_write_bytes: Some(0),
                                app: Some("Visual Studio Code".into()),
                                unit: Some("app-code.scope".into()),
                                kthread: false,
                            },
                        ]
                    } else {
                        walker.walk(ctx.sysfs.root(), now)
                    };
                    app_tracker.observe(&procs);
                    let apps = app_tracker.rows().to_vec();
                    let _ = ev_tx.try_send(GuiEvent::Processes { procs, apps });
                }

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

async fn send_ipc_op(
    sock_path: &Path,
    op: IpcOp,
    params: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let stream = tokio::time::timeout(Duration::from_millis(450), UnixStream::connect(sock_path))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| e.to_string())?;
    let (rd, mut wr) = stream.into_split();
    let req = IpcRequest {
        v: 1,
        id: "gui-req".into(),
        op,
        params,
    };
    let line = format!("{}\n", serde_json::to_string(&req).unwrap_or_default());
    wr.write_all(line.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    wr.flush().await.map_err(|e| e.to_string())?;

    let mut lines = BufReader::new(rd).lines();
    let first = tokio::time::timeout(Duration::from_millis(600), lines.next_line())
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
    Ok(resp.data.unwrap_or(serde_json::Value::Null))
}

async fn query_daemon_status(sock_path: &Path) -> Result<DaemonStatus, String> {
    let data = send_ipc_op(sock_path, IpcOp::Status, serde_json::json!({})).await?;
    serde_json::from_value::<DaemonStatus>(data).map_err(|e| e.to_string())
}

async fn notify_res(ev_tx: &async_channel::Sender<GuiEvent>, res: Result<String, String>) {
    match res {
        Ok(msg) => {
            let _ = ev_tx.send(GuiEvent::ActionOk(msg)).await;
        }
        Err(e) => {
            let _ = ev_tx.send(GuiEvent::ActionErr(e)).await;
        }
    }
}

async fn write_armoury_attr(ctx: &BackendCtx, name: &str, value: i64) -> Result<(), String> {
    if ctx.sysfs.is_fake() {
        return ctx
            .sysfs
            .set_attribute(name, value)
            .map_err(|e| e.to_string());
    }
    if let Some(d) = ctx.dbus().await {
        if d.set_platform_attr(name, value).await.is_ok() {
            return Ok(());
        }
    }
    let full =
        format!("/sys/class/firmware-attributes/asus-armoury/attributes/{name}/current_value");
    write_via_helper_async(&[(full, value.to_string())], None, true)
        .await
        .map_err(|e| e.to_string())
}

async fn handle_command(
    cmd: GuiCommand,
    ctx: &BackendCtx,
    ev_tx: &async_channel::Sender<GuiEvent>,
) {
    match cmd {
        GuiCommand::SetProfile(p) => {
            let res = if ctx.use_fake_world || ctx.sysfs.is_fake() {
                ctx.sysfs.set_profile(p)
            } else if let Some(d) = ctx.dbus().await {
                d.set_profile(p).await.map(|_| ())
            } else {
                ctx.sysfs.set_profile(p)
            };
            notify_res(
                ev_tx,
                res.map(|()| format!("Profile set to {}", p.cli_name()))
                    .map_err(|e| e.to_string()),
            )
            .await;
        }
        GuiCommand::SetChargeLimit(pct) => {
            let res = if ctx.use_fake_world || ctx.sysfs.is_fake() {
                ctx.sysfs.set_battery_threshold(pct)
            } else if let Some(d) = ctx.dbus().await {
                d.set_battery_threshold(pct).await
            } else {
                ctx.sysfs.set_battery_threshold(pct)
            };
            notify_res(
                ev_tx,
                res.map(|()| format!("Charge limit set to {pct}%"))
                    .map_err(|e| e.to_string()),
            )
            .await;
        }
        GuiCommand::OneShotFullCharge => {
            let res = if let Some(d) = ctx.dbus().await {
                d.one_shot_full_charge().await.map_err(|e| e.to_string())
            } else {
                Err("asusd D-Bus interface unavailable".to_string())
            };
            notify_res(
                ev_tx,
                res.map(|()| "One-shot 100% charge enabled".to_string()),
            )
            .await;
        }
        GuiCommand::SetKbdBrightness(lvl) => {
            let res = if ctx.use_fake_world || ctx.sysfs.is_fake() {
                ctx.sysfs.set_kbd_brightness(lvl)
            } else if let Some(d) = ctx.dbus().await {
                d.set_kbd_brightness(lvl).await
            } else {
                ctx.sysfs.set_kbd_brightness(lvl)
            };
            notify_res(
                ev_tx,
                res.map(|()| format!("Keyboard brightness set to {lvl}"))
                    .map_err(|e| e.to_string()),
            )
            .await;
        }
        GuiCommand::SetKbdEffect(fx) => {
            let res = if let Some(d) = ctx.dbus().await {
                d.set_kbd_effect(&fx).await.map_err(|e| e.to_string())
            } else {
                Err("asusd Aura interface unavailable".to_string())
            };
            notify_res(
                ev_tx,
                res.map(|()| "Keyboard hardware effect applied".to_string()),
            )
            .await;
        }
        GuiCommand::FetchKbdState => {
            let bri = ctx.sysfs.get_kbd_brightness().unwrap_or((3, 3));
            let rgb = match ctx.dbus().await {
                Some(d) => d.get_kbd_rgb().await.ok(),
                None => None,
            };
            let cfg = AppConfig::load(Some(&config_path())).unwrap_or_default();
            let _ = ev_tx
                .send(GuiEvent::KbdStateLoaded {
                    brightness: bri,
                    rgb,
                    config: Box::new(cfg),
                })
                .await;
        }
        GuiCommand::ReloadDaemon => {
            if ctx.sock_path.exists() {
                let res = send_ipc_op(&ctx.sock_path, IpcOp::Reload, serde_json::json!({})).await;
                notify_res(
                    ev_tx,
                    res.map(|_| "Daemon configuration reloaded".to_string()),
                )
                .await;
            }
        }
        GuiCommand::ControlAsusiusd(action) => {
            let svc_unit = ServiceUnit {
                name: "asusiusd.service".into(),
                description: "Asusius background daemon".into(),
                load_state: "loaded".into(),
                active_state: "inactive".into(),
                sub_state: "dead".into(),
                unit_file_state: "enabled".into(),
                unit_type: "service".into(),
                main_pid: None,
                memory_bytes: None,
                tasks_current: None,
                cgroup_path: None,
                path: String::new(),
                object_path: String::new(),
                scope: ServiceScope::User,
                core_protected: false,
            };
            let res = if ctx.use_fake_world {
                ctx.services_fake.act(&svc_unit, action).await
            } else {
                ctx.services_real.act(&svc_unit, action).await
            };
            notify_res(
                ev_tx,
                res.map(|s| format!("asusiusd: {s}"))
                    .map_err(|e| e.to_string()),
            )
            .await;
            if ctx.sock_path.exists() {
                if let Ok(st) = query_daemon_status(&ctx.sock_path).await {
                    let _ = ev_tx.send(GuiEvent::DaemonStatus(Box::new(st))).await;
                }
            }
        }
        GuiCommand::FetchDaemonActivity => {
            let log_path = state_dir().join("daemon.log");
            let mut lines = if let Ok(txt) = std::fs::read_to_string(&log_path) {
                txt.lines()
                    .rev()
                    .take(40)
                    .map(|l| l.to_string())
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            if lines.is_empty() && ctx.sock_path.exists() {
                if let Ok(st) = query_daemon_status(&ctx.sock_path).await {
                    lines.push(format!(
                        "daemon v{} active={} profile={} scenario={} game_mode={}",
                        st.version,
                        st.running,
                        st.profile.as_deref().unwrap_or("–"),
                        st.active_scenario.as_deref().unwrap_or("none"),
                        st.game_mode_active
                    ));
                }
            }
            let _ = ev_tx.send(GuiEvent::DaemonActivityLoaded(lines)).await;
        }
        GuiCommand::SaveAppConfig {
            config,
            reload_daemon,
        } => {
            if let Err(e) = config.validate() {
                let _ = ev_tx.send(GuiEvent::ActionErr(e.to_string())).await;
                return;
            }
            let path = config_path();
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match write_json_atomic(&path, &config, true) {
                Ok(()) => {
                    if reload_daemon && ctx.sock_path.exists() {
                        let _ =
                            send_ipc_op(&ctx.sock_path, IpcOp::Reload, serde_json::json!({})).await;
                    }
                    let _ = ev_tx
                        .send(GuiEvent::ActionOk("Configuration saved".into()))
                        .await;
                }
                Err(e) => {
                    let _ = ev_tx.send(GuiEvent::ActionErr(e.to_string())).await;
                }
            }
        }
        GuiCommand::SignalProcess { pid, force_kill } => {
            if let Err(msg) = validate_signal_target(pid, std::process::id()) {
                let _ = ev_tx.send(GuiEvent::ActionErr(msg)).await;
                return;
            }
            let Some(target) = rustix::process::Pid::from_raw(pid as i32) else {
                let _ = ev_tx.send(GuiEvent::ActionErr("Invalid PID".into())).await;
                return;
            };
            let sig = if force_kill {
                rustix::process::Signal::KILL
            } else {
                rustix::process::Signal::TERM
            };
            let res = rustix::process::kill_process(target, sig)
                .map(|()| {
                    format!(
                        "Sent {} to PID {pid}",
                        if force_kill { "SIGKILL" } else { "SIGTERM" }
                    )
                })
                .map_err(|e| format!("Failed to signal PID {pid}: {e}"));
            notify_res(ev_tx, res).await;
        }
        GuiCommand::FetchServices(scope) => {
            let res = if ctx.use_fake_world {
                ctx.services_fake.list_units(scope, false).await
            } else {
                ctx.services_real.list_units(scope, false).await
            };
            let _ = ev_tx
                .send(GuiEvent::ServicesLoaded {
                    scope,
                    units: res.map_err(|e| e.to_string()),
                })
                .await;
        }
        GuiCommand::ServiceAction {
            scope,
            unit,
            action,
        } => {
            let res = if ctx.use_fake_world {
                ctx.services_fake.act(&unit, action).await
            } else {
                ctx.services_real.act(&unit, action).await
            };
            notify_res(ev_tx, res.map_err(|e| e.to_string())).await;
            let list_res = if ctx.use_fake_world {
                ctx.services_fake.list_units(scope, true).await
            } else {
                ctx.services_real.list_units(scope, true).await
            };
            let _ = ev_tx
                .send(GuiEvent::ServicesLoaded {
                    scope,
                    units: list_res.map_err(|e| e.to_string()),
                })
                .await;
        }
        GuiCommand::FetchServiceDetails(unit) => {
            let details = if ctx.use_fake_world {
                ctx.services_fake.details(&unit).await
            } else {
                ctx.services_real.details(&unit).await
            };
            let _ = ev_tx
                .send(GuiEvent::ServiceDetailsLoaded {
                    name: unit.name,
                    details,
                })
                .await;
        }
        GuiCommand::FetchDgpuCulprits => {
            let rep = if ctx.use_fake_world {
                DgpuCulpritReport {
                    present: true,
                    pci_addr: Some("0000:01:00.0".into()),
                    runtime_status: Some("suspended".into()),
                    power_state: Some("D3cold".into()),
                    dgpu_active: false,
                    on_ac: Some(true),
                    power_w: None,
                    culprits: Vec::new(),
                    note: "Fake world: dGPU suspended in D3cold.".into(),
                }
            } else if ctx.sock_path.exists() {
                match send_ipc_op(&ctx.sock_path, IpcOp::GetCulprits, serde_json::json!({})).await {
                    Ok(val) => serde_json::from_value::<DgpuCulpritReport>(val)
                        .unwrap_or_else(|_| detect_dgpu_culprits_with(&ctx.sysfs, &NoopNvml)),
                    Err(_) => detect_dgpu_culprits_with(&ctx.sysfs, &NoopNvml),
                }
            } else {
                detect_dgpu_culprits_with(&ctx.sysfs, &NoopNvml)
            };
            let _ = ev_tx
                .send(GuiEvent::DgpuCulpritsLoaded(Box::new(rep)))
                .await;
        }
        GuiCommand::StartDiskScan(root) => {
            ctx.disk_scan_cancel.store(false, Ordering::SeqCst);
            let cancel = Arc::clone(&ctx.disk_scan_cancel);
            let tx = ev_tx.clone();
            tokio::task::spawn_blocking(move || {
                let res = scan_disk(&root, Some(cancel.as_ref())).map_err(|e| e.to_string());
                let _ = tx.send_blocking(GuiEvent::DiskScanDone(res));
            });
        }
        GuiCommand::CancelDiskScan => {
            ctx.disk_scan_cancel.store(true, Ordering::SeqCst);
        }
        GuiCommand::FetchDisplayState => {
            let res = if ctx.use_fake_world {
                ctx.display_fake.get_state().await
            } else {
                ctx.display_real.get_state().await
            };
            let _ = ev_tx
                .send(GuiEvent::DisplayStateLoaded(res.map_err(|e| e.to_string())))
                .await;
        }
        GuiCommand::ApplyDisplayRefresh {
            state,
            connector,
            hz,
        } => {
            let mon = state.monitors.iter().find(|m| m.connector == connector);
            let mode_id = mon
                .and_then(|m| select_refresh_mode(m, hz))
                .map(|m| m.id.clone());
            let Some(mode_id) = mode_id else {
                let _ = ev_tx
                    .send(GuiEvent::ActionErr(format!(
                        "Refresh rate {hz:.0} Hz unavailable for {connector}"
                    )))
                    .await;
                return;
            };
            let res = if ctx.use_fake_world {
                ctx.display_fake
                    .set_mode(&state, &connector, &mode_id)
                    .await
            } else {
                ctx.display_real
                    .set_mode(&state, &connector, &mode_id)
                    .await
            };
            notify_res(
                ev_tx,
                res.map(|()| format!("{connector} set to {hz:.0} Hz"))
                    .map_err(|e| e.to_string()),
            )
            .await;
            let refreshed = if ctx.use_fake_world {
                ctx.display_fake.get_state().await
            } else {
                ctx.display_real.get_state().await
            };
            let _ = ev_tx
                .send(GuiEvent::DisplayStateLoaded(
                    refreshed.map_err(|e| e.to_string()),
                ))
                .await;
        }
        GuiCommand::FetchUPowerHistory(range) => {
            let dev_res = if ctx.use_fake_world {
                ctx.upower_fake.enumerate_devices().await
            } else {
                ctx.upower_real.enumerate_devices().await
            };
            match dev_res {
                Ok(devices) => {
                    let bat_path = devices
                        .iter()
                        .find(|d| d.power_supply && d.is_rechargeable)
                        .map(|d| d.object_path.clone())
                        .unwrap_or_else(|| "/org/freedesktop/UPower/devices/DisplayDevice".into());
                    let hist_res = if ctx.use_fake_world {
                        ctx.upower_fake.get_history(&bat_path, range).await
                    } else {
                        ctx.upower_real.get_history(&bat_path, range).await
                    };
                    let (mut series, err) = match hist_res {
                        Ok(s) => (s, None),
                        Err(e) => (PowerHistorySeries::default(), Some(e.to_string())),
                    };
                    if series.voltage.is_empty() && !ctx.use_fake_world {
                        let vstore = LocalVoltageStore::default();
                        let now = now_s();
                        let min_ts = now - f64::from(range.timespan_secs());
                        series.voltage = vstore
                            .read_all(None, Some(now))
                            .into_iter()
                            .filter(|v| v.ts >= min_ts)
                            .map(|v| HistoryPoint {
                                ts: v.ts,
                                value: v.voltage_v,
                                state: v.state,
                            })
                            .collect();
                    }
                    let _ = ev_tx
                        .send(GuiEvent::UPowerLoaded {
                            devices,
                            series,
                            range,
                            err,
                        })
                        .await;
                }
                Err(e) => {
                    let _ = ev_tx
                        .send(GuiEvent::UPowerLoaded {
                            devices: Vec::new(),
                            series: PowerHistorySeries::default(),
                            range,
                            err: Some(e.to_string()),
                        })
                        .await;
                }
            }
        }
        GuiCommand::FetchBatteryAnalytics => {
            let health = ctx.sysfs.read_battery_health_summary();
            let store = asusius_core::analytics::AnalyticsStore::new(
                state_dir().join("power_analytics.jsonl"),
            );
            let rows = store.read_since(None, 2000).unwrap_or_default();
            let summary =
                summarize_samples(&rows, health.energy_full_wh, health.energy_full_design_wh);
            let _ = ev_tx
                .send(GuiEvent::BatteryAnalyticsLoaded {
                    health: Box::new(health),
                    summary: Box::new(summary),
                })
                .await;
        }
        GuiCommand::FetchGpuStatus => {
            let res = if let Some(d) = ctx.dbus().await {
                d.get_gpu_status().await.map_err(|e| e.to_string())
            } else {
                Err("supergfxd unavailable".into())
            };
            let _ = ev_tx.send(GuiEvent::GpuStatusLoaded(res)).await;
        }
        GuiCommand::SetGpuMode(mode) => {
            let res = if let Some(d) = ctx.dbus().await {
                d.set_gpu_mode(mode)
                    .await
                    .map(|act| format!("GPU mode set to {} ({act:?})", mode.as_str()))
                    .map_err(|e| e.to_string())
            } else {
                Err("supergfxd unavailable".into())
            };
            notify_res(ev_tx, res).await;
            if let Some(d) = ctx.dbus().await {
                if let Ok(st) = d.get_gpu_status().await {
                    let _ = ev_tx.send(GuiEvent::GpuStatusLoaded(Ok(st))).await;
                }
            }
        }
        GuiCommand::FetchFanCurves(profile) => {
            let res = if ctx.use_fake_world || ctx.sysfs.is_fake() {
                ctx.sysfs.get_fan_curves().map_err(|e| e.to_string())
            } else if let Some(d) = ctx.dbus().await {
                d.get_fan_curves(profile).await.map_err(|e| e.to_string())
            } else {
                ctx.sysfs.get_fan_curves().map_err(|e| e.to_string())
            };
            let _ = ev_tx
                .send(GuiEvent::FanCurvesLoaded {
                    profile,
                    curves: res,
                })
                .await;
        }
        GuiCommand::SetFanCurve { profile, curve } => {
            let res = if let Some(d) = ctx.dbus().await {
                d.set_fan_curve(profile, &curve)
                    .await
                    .map(|()| format!("Applied {} fan curve for {}", curve.fan, profile.cli_name()))
                    .map_err(|e| e.to_string())
            } else {
                Err("asusd FanCurves interface unavailable".into())
            };
            notify_res(ev_tx, res).await;
        }
        GuiCommand::ResetFanCurves(profile) => {
            let res = if let Some(d) = ctx.dbus().await {
                d.reset_fan_curves(profile)
                    .await
                    .map(|()| format!("Reset fan curves for {}", profile.cli_name()))
                    .map_err(|e| e.to_string())
            } else {
                Err("asusd FanCurves interface unavailable".into())
            };
            notify_res(ev_tx, res).await;
            if let Some(d) = ctx.dbus().await {
                let refreshed = d.get_fan_curves(profile).await.map_err(|e| e.to_string());
                let _ = ev_tx
                    .send(GuiEvent::FanCurvesLoaded {
                        profile,
                        curves: refreshed,
                    })
                    .await;
            }
        }
        GuiCommand::FetchPowerAndFirmware => {
            let (limits, attrs, cfg) = if ctx.use_fake_world && !ctx.sysfs.is_fake() {
                (Vec::new(), Vec::new(), AppConfig::default())
            } else {
                (
                    ctx.sysfs.get_limits().unwrap_or_default(),
                    ctx.sysfs.get_attributes().unwrap_or_default(),
                    AppConfig::load(Some(&config_path())).unwrap_or_default(),
                )
            };
            let _ = ev_tx
                .send(GuiEvent::PowerAndFirmwareLoaded {
                    limits,
                    attrs,
                    config: Box::new(cfg),
                })
                .await;
        }
        GuiCommand::SetPowerLimit { name, value } => {
            let res = if ctx.sysfs.is_fake() {
                ctx.sysfs
                    .set_limit(&name, value)
                    .map(|()| format!("{name} set to {value}"))
                    .map_err(|e| e.to_string())
            } else {
                write_armoury_attr(ctx, &name, value)
                    .await
                    .map(|()| format!("{name} set to {value}"))
            };
            notify_res(ev_tx, res).await;
        }
        GuiCommand::SetPlatformAttr { name, value } => {
            let res = write_armoury_attr(ctx, &name, value)
                .await
                .map(|()| format!("{name} set to {value}"));
            notify_res(ev_tx, res).await;
        }
        GuiCommand::ApplyScenario(id) => {
            if ctx.sock_path.exists() {
                let res = send_ipc_op(
                    &ctx.sock_path,
                    IpcOp::ApplyScenario,
                    serde_json::json!({ "id": id }),
                )
                .await;
                notify_res(ev_tx, res.map(|_| format!("Applied scenario {id}"))).await;
            } else {
                let cfg = AppConfig::load(Some(&config_path())).unwrap_or_default();
                if let Some(sc) = cfg.all_scenarios().into_iter().find(|s| s.id == id) {
                    let res = ctx
                        .sysfs
                        .set_profile(sc.profile)
                        .map(|()| format!("Applied scenario {}", sc.name))
                        .map_err(|e| e.to_string());
                    notify_res(ev_tx, res).await;
                } else {
                    let _ = ev_tx
                        .send(GuiEvent::ActionErr(format!("Unknown scenario {id}")))
                        .await;
                }
            }
        }
        GuiCommand::RestoreScenario => {
            let res = if ctx.sock_path.exists() {
                send_ipc_op(
                    &ctx.sock_path,
                    IpcOp::ApplyScenario,
                    serde_json::json!({ "id": "balanced" }),
                )
                .await
                .map(|_| "Restored Balanced scenario".to_string())
            } else {
                ctx.sysfs
                    .set_profile(Profile::Balanced)
                    .map(|()| "Restored Balanced profile".to_string())
                    .map_err(|e| e.to_string())
            };
            notify_res(ev_tx, res).await;
        }
        GuiCommand::CheckUpdates => {
            let res = if ctx.use_fake_world {
                ctx.updates_fake.check(ctx.sysfs.root()).await
            } else {
                ctx.updates_real.check(ctx.sysfs.root()).await
            };
            let _ = ev_tx
                .send(GuiEvent::UpdatesChecked(res.map_err(|e| e.to_string())))
                .await;
        }
        GuiCommand::ProbeAptRepos => {
            let origins = discover_apt_origins(ctx.sysfs.root());
            let proxy = ProxyConfig::from_root_and_env(ctx.sysfs.root());
            let res = if origins.is_empty() {
                Vec::new()
            } else {
                probe_origins(&origins, &proxy, DEFAULT_PREFLIGHT_TIMEOUT).await
            };
            let _ = ev_tx.send(GuiEvent::PreflightDone(res)).await;
        }
        GuiCommand::FetchChangelog(item) => {
            let res = if ctx.use_fake_world {
                ctx.updates_fake.fetch_changelog(&item).await
            } else {
                ctx.updates_real.fetch_changelog(&item).await
            };
            let _ = ev_tx
                .send(GuiEvent::ChangelogLoaded(res.map_err(|e| e.to_string())))
                .await;
        }
        GuiCommand::ApplyUpdates { report, selection } => {
            let _ = ev_tx
                .send(GuiEvent::UpdateProgress(UpdateProgress {
                    source: "all".into(),
                    stage: "applying".into(),
                    fraction: 0.25,
                    line: "Applying selected updates…".into(),
                }))
                .await;
            let before_map: BTreeMap<String, String> = report
                .items()
                .into_iter()
                .filter_map(|i| i.current.as_ref().map(|c| (i.id.clone(), c.clone())))
                .collect();
            let res = if ctx.use_fake_world {
                ctx.updates_fake.apply(&report, &selection).await
            } else {
                ctx.updates_real.apply(&report, &selection).await
            };
            match res {
                Ok(rec) => {
                    let after_map: BTreeMap<String, String> = rec
                        .items
                        .iter()
                        .filter_map(|i| {
                            i.new_version
                                .as_ref()
                                .or(i.old_version.as_ref())
                                .map(|v| (i.id.clone(), v.clone()))
                        })
                        .collect();
                    let diffs = if rec.diffs.is_empty() {
                        diff_package_versions(&before_map, &after_map)
                    } else {
                        rec.diffs.clone()
                    };
                    let store = UpdatesHistoryStore::new(default_updates_history_path());
                    let _ = store.append(&rec);
                    let _ = ev_tx
                        .send(GuiEvent::UpdatesApplied {
                            diffs,
                            ok: true,
                            summary: format!("Updated {} item(s)", rec.items.len()),
                        })
                        .await;
                    let hist = store.read(None, None);
                    let _ = ev_tx.send(GuiEvent::UpdateHistoryLoaded(hist)).await;
                }
                Err(e) => {
                    let _ = ev_tx
                        .send(GuiEvent::UpdatesApplied {
                            diffs: Vec::new(),
                            ok: false,
                            summary: e.to_string(),
                        })
                        .await;
                }
            }
        }
        GuiCommand::FetchUpdateHistory => {
            let store = UpdatesHistoryStore::new(default_updates_history_path());
            let hist = store.read(None, None);
            let _ = ev_tx.send(GuiEvent::UpdateHistoryLoaded(hist)).await;
        }
        GuiCommand::FetchCapabilities => {
            let (dmi, caps) = if ctx.use_fake_world && !ctx.sysfs.is_fake() {
                (
                    DmiInfo {
                        sys_vendor: "ASUSTeK COMPUTER INC.".into(),
                        product_name: "ASUS TUF Gaming F16 FX608JHR".into(),
                        board_name: "FX608JHR".into(),
                        bios_version: "306".into(),
                        ..DmiInfo::default()
                    },
                    BTreeMap::new(),
                )
            } else {
                let dmi = ctx.sysfs.read_dmi_safe();
                let mut caps = ctx.sysfs.probe();
                if let Some(d) = ctx.dbus().await {
                    if d.get_gpu_status().await.is_ok() {
                        caps.insert(Capability::GpuMode, CapStatus::ok());
                    }
                    if d.get_kbd_rgb().await.is_ok() {
                        caps.insert(Capability::KbdRgb, CapStatus::ok());
                    }
                    if d.get_fan_curves(Profile::Balanced).await.is_ok() {
                        caps.insert(Capability::FanCurves, CapStatus::ok());
                    }
                }
                (dmi, caps)
            };
            let _ = ev_tx.send(GuiEvent::CapabilitiesLoaded { dmi, caps }).await;
        }
        GuiCommand::Shutdown => {}
    }
}
