// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Background `tokio` bridge for telemetry, process walking, daemon IPC, systemd,
//! UPower, Mutter display, disk space scanning, updates, and async hardware writes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use asusius_core::analytics::{summarize_samples, AnalyticsSummary};
use asusius_core::automation::{parse_rules_from_values, AutomationRule};
use asusius_core::config::{
    clear_one_shot_charge_state, config_path, load_hardware_state, load_one_shot_charge_state,
    runtime_dir, save_one_shot_charge_state, state_dir, update_hardware_state, AppConfig,
    ConfigPatch, OneShotChargeState, KNOWN_ARMOURY_ATTRS,
};
use asusius_core::ipc::{IpcEvent, IpcOp, IpcRequest, IpcResponse};
use asusius_core::models::{
    CapStatus, Capability, ChangelogEntry, FanCurve, FirmwareAttribute, GpuBackend, GpuMode,
    GpuStatus, KbdEffect, KbdPowerZoneState, KbdRgbState, PowerLimit, PpdStatus, Profile,
    RepoProbeResult, UpdateItem,
};
use asusius_core::quirks::DmiInfo;
use asusius_sys::apt_preflight::{
    discover_apt_origins, probe_origins, ProxyConfig, DEFAULT_PREFLIGHT_TIMEOUT,
};
use asusius_sys::culprits::{detect_dgpu_culprits_with, DgpuCulpritReport};
use asusius_sys::dbus::{
    asusd_is_running, new_shared_bus, DbusTransport, MockDbusTransport, SharedBusCell,
    ZbusTransport,
};
use asusius_sys::disk::{scan_disk, DiskScanResult};
use asusius_sys::display::{
    select_refresh_mode, DisplayConfigBackend, DisplayState, FakeDisplayConfig, MutterDisplayConfig,
};
use asusius_sys::nvml::{IpcNvmlProvider, NvmlProcessEntry};
use asusius_sys::procs::{
    inspect_process, set_process_priority_safe, signal_process_safe, ProcEntry, ProcessDetails,
    ProcessWalker,
};
use asusius_sys::sampler::{
    AppMemoryRow, AppMemoryTracker, DrmClientEntry, FakeWorld, FakeWorldMode, MemHistory,
    MemHistorySlot, StaticSystemInfo, TelemetrySampler, TelemetrySnapshot,
};
use asusius_sys::services::{
    FakeServicesBackend, ServiceAction, ServiceDetails, ServiceScope, ServiceUnit, ServicesBackend,
    SystemdDbusServices,
};
use asusius_sys::sysfs::{
    populate_fake_world_root, write_via_helper_async, BatteryHealthSummary, CpuTuningState,
    SysfsBackend,
};
use asusius_sys::updates_runner::{
    default_updates_history_path, diff_package_versions, extract_failed_apt_hosts,
    write_updates_cache, ApplySelection, FakeUpdatesRunner, SystemUpdatesRunner, UpdateProgress,
    UpdateRunRecord, UpdatesHistoryStore, UpdatesReport, UpdatesRunner, VersionDiff,
};
use asusius_sys::upower::{
    FakeUPower, HistoryPoint, HistoryRange, LocalVoltageStore, PowerDevice, PowerHistorySeries,
    UPowerBackend, UPowerDbus,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::chartmath::SeriesRing;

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
    pub active_scenario_owner: Option<asusius_core::ScenarioOwner>,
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
    pub active_rules: Vec<String>,
    #[serde(default)]
    pub automation_holders: BTreeMap<String, String>,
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
    SetKbdPowerStates(Vec<KbdPowerZoneState>),
    FetchKbdState,
    RefreshProcesses,
    ReloadDaemon,
    ControlAsusiusd(ServiceAction),
    FetchDaemonActivity,
    PatchAppConfig {
        patch: ConfigPatch,
        reload_daemon: bool,
    },
    SignalProcess {
        pid: u32,
        starttime: u64,
        force_kill: bool,
    },
    InspectProcess {
        pid: u32,
        expected_start: Option<u64>,
    },
    SetProcessPriority {
        pid: u32,
        starttime: u64,
        nice: i32,
    },
    FetchServices(ServiceScope),
    ServiceAction {
        scope: ServiceScope,
        unit: ServiceUnit,
        action: ServiceAction,
    },
    FetchServiceDetails(ServiceUnit),
    FetchServiceLogs {
        unit: ServiceUnit,
        lines: usize,
    },
    FetchDgpuCulprits,
    StartDiskScan(PathBuf),
    CancelDiskScan,
    FetchDisplayState,
    ApplyDisplayRefresh {
        state: DisplayState,
        connector: String,
        hz: f64,
    },
    FetchPanelOverdrive,
    SetPanelOverdrive(bool),
    FetchUPowerHistory(HistoryRange),
    FetchUPowerDeviceHistory {
        range: HistoryRange,
        device_path: Option<String>,
        generation: u64,
    },
    FetchBatteryAnalytics,
    FetchGpuStatus,
    SetGpuMode(GpuMode),
    FetchFanCurves {
        profile: Profile,
        request_id: u64,
    },
    SetFanCurve {
        profile: Profile,
        fan_key: String,
        revision: u64,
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
    SetCpuTurboBoost(bool),
    SetCpuEpp(String),
    ApplyScenario(String),
    RestoreScenario,
    AutomationDryRun {
        rule: Option<serde_json::Value>,
    },
    CheckExtensionStatus,
    EnableExtension,
    RebootSystem,
    CheckUpdates,
    RefreshUpdates {
        refresh_metadata: bool,
        skip_unreachable: bool,
    },
    CancelUpdates,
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
    ProcessDetailsLoaded(Box<ProcessDetails>),
    DaemonStatus(Box<DaemonStatus>),
    IpcPush(IpcEvent),
    ServicesLoaded {
        scope: ServiceScope,
        units: Result<Vec<ServiceUnit>, String>,
    },
    ServiceDetailsLoaded {
        name: String,
        details: ServiceDetails,
    },
    ServiceLogsLoaded {
        name: String,
        scope: ServiceScope,
        result: std::result::Result<String, String>,
    },
    DgpuCulpritsLoaded(Box<DgpuCulpritReport>),
    DiskScanDone(Result<DiskScanResult, String>),
    DisplayStateLoaded(Result<DisplayState, String>),
    PanelOverdriveLoaded(Result<bool, String>),
    UPowerLoaded {
        devices: Vec<PowerDevice>,
        device_path: Option<String>,
        series: PowerHistorySeries,
        range: HistoryRange,
        generation: u64,
        err: Option<String>,
    },
    BatteryAnalyticsLoaded {
        health: Box<BatteryHealthSummary>,
        summary: Box<AnalyticsSummary>,
    },
    GpuStatusLoaded(Result<GpuStatus, String>),
    FanCurvesLoaded {
        profile: Profile,
        request_id: u64,
        curves: Result<Vec<FanCurve>, String>,
    },
    FanCurveApplied {
        profile: Profile,
        fan_key: String,
        revision: u64,
        result: Result<FanCurve, String>,
    },
    PowerAndFirmwareLoaded {
        limits: Vec<PowerLimit>,
        attrs: Vec<FirmwareAttribute>,
        pending_reboot: Option<bool>,
        cpu_tuning: CpuTuningState,
        ppd: Option<PpdStatus>,
        asusd_coexistence: Option<asusius_sys::sysfs::AsusdCoexistenceWarning>,
        config: Box<AppConfig>,
    },
    KbdStateLoaded {
        brightness: (u32, u32),
        rgb: Option<KbdRgbState>,
        power_states: Option<Vec<KbdPowerZoneState>>,
        config: Box<AppConfig>,
    },
    DaemonActivityLoaded(Vec<String>),
    AutomationDryRunLoaded(Result<serde_json::Value, String>),
    ExtensionStatusLoaded {
        installed: bool,
        enabled: bool,
        state: String,
        detail: String,
    },
    UpdatesChecked(Result<UpdatesReport, String>),
    PreflightDone(Vec<RepoProbeResult>),
    ChangelogLoaded(Result<ChangelogEntry, String>),
    UpdateProgress(UpdateProgress),
    UpdatesApplied {
        diffs: Vec<VersionDiff>,
        ok: bool,
        summary: String,
        error_detail: Option<String>,
        failed_repos: Vec<String>,
    },
    UpdateHistoryLoaded(Vec<UpdateRunRecord>),
    CapabilitiesLoaded {
        dmi: DmiInfo,
        caps: BTreeMap<Capability, CapStatus>,
    },
    ActionOk(String),
    ActionErr(String),
}

const TELEMETRY_RING_CAP: usize = 260;
pub const MEM_HISTORY_RING_CAP: usize = 610;
const TRANSIENT_SERIES_TTL_S: f64 = 300.0;
const MAX_INACTIVE_SERIES_ENTRIES: usize = 16;

fn push_opt_ring(ring: &mut SeriesRing, t: f64, val: Option<f64>) {
    if let Some(v) = val.filter(|x| x.is_finite()) {
        ring.push(t, v);
    }
}

/// Shared continuous 300s telemetry rings populated by the background loop so monitor
/// pages read uninterrupted history on mount and across page switches.
#[derive(Debug)]
pub struct SharedTelemetryStore {
    pub cpu_total: SeriesRing,
    pub cpu_user: SeriesRing,
    pub cpu_sys: SeriesRing,
    pub cpu_iowait: SeriesRing,
    pub cpu_mhz: SeriesRing,
    pub cpu_temp: SeriesRing,
    pub cores: BTreeMap<u32, SeriesRing>,

    pub mem_used: SeriesRing,
    pub mem_anon: SeriesRing,
    pub mem_file: SeriesRing,
    pub mem_slab: SeriesRing,
    pub mem_shmem: SeriesRing,
    pub mem_used_gib: SeriesRing,
    pub mem_avail_gib: SeriesRing,
    pub mem_anon_gib: SeriesRing,
    pub mem_file_gib: SeriesRing,
    pub mem_slab_gib: SeriesRing,
    pub mem_shmem_gib: SeriesRing,
    pub mem_psi_some: SeriesRing,
    pub mem_psi_full: SeriesRing,
    pub mem_swap_in_bps: SeriesRing,
    pub mem_swap_out_bps: SeriesRing,
    pub mem_swap_used_gib: SeriesRing,
    pub mem_reclaim_cache_gib: SeriesRing,

    pub dgpu_util: SeriesRing,
    pub dgpu_vram_pct: SeriesRing,
    pub dgpu_gr_mhz: SeriesRing,
    pub dgpu_mem_mhz: SeriesRing,
    pub dgpu_temp: SeriesRing,
    pub dgpu_power: SeriesRing,
    pub dgpu_enc: SeriesRing,
    pub dgpu_dec: SeriesRing,

    pub igpu_util: SeriesRing,
    pub igpu_act_mhz: SeriesRing,
    pub igpu_temp: SeriesRing,

    pub fan_cpu: SeriesRing,
    pub fan_gpu: SeriesRing,
    pub temp_cpu: SeriesRing,
    pub temp_gpu: SeriesRing,
    pub temp_pkg: SeriesRing,
    pub temp_ssd: SeriesRing,
    pub temp_mem: SeriesRing,

    pub disk_read: BTreeMap<String, SeriesRing>,
    pub disk_write: BTreeMap<String, SeriesRing>,
    pub disk_read_bps: BTreeMap<String, SeriesRing>,
    pub disk_write_bps: BTreeMap<String, SeriesRing>,
    pub disk_busy: BTreeMap<String, SeriesRing>,
    pub disk_await_ms: BTreeMap<String, SeriesRing>,
    pub disk_read_total: SeriesRing,
    pub disk_write_total: SeriesRing,
    disk_last_seen: BTreeMap<String, f64>,

    pub net_rx: BTreeMap<String, SeriesRing>,
    pub net_tx: BTreeMap<String, SeriesRing>,
    pub net_rx_total: SeriesRing,
    pub net_tx_total: SeriesRing,
    net_last_seen: BTreeMap<String, f64>,

    pub battery_watts: SeriesRing,

    pub latest: Option<TelemetrySnapshot>,
    pub latest_mono_t: f64,
}

impl Default for SharedTelemetryStore {
    fn default() -> Self {
        Self {
            cpu_total: SeriesRing::new(TELEMETRY_RING_CAP),
            cpu_user: SeriesRing::new(TELEMETRY_RING_CAP),
            cpu_sys: SeriesRing::new(TELEMETRY_RING_CAP),
            cpu_iowait: SeriesRing::new(TELEMETRY_RING_CAP),
            cpu_mhz: SeriesRing::new(TELEMETRY_RING_CAP),
            cpu_temp: SeriesRing::new(TELEMETRY_RING_CAP),
            cores: BTreeMap::new(),
            mem_used: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_anon: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_file: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_slab: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_shmem: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_used_gib: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_avail_gib: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_anon_gib: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_file_gib: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_slab_gib: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_shmem_gib: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_psi_some: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_psi_full: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_swap_in_bps: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_swap_out_bps: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_swap_used_gib: SeriesRing::new(MEM_HISTORY_RING_CAP),
            mem_reclaim_cache_gib: SeriesRing::new(MEM_HISTORY_RING_CAP),
            dgpu_util: SeriesRing::new(TELEMETRY_RING_CAP),
            dgpu_vram_pct: SeriesRing::new(TELEMETRY_RING_CAP),
            dgpu_gr_mhz: SeriesRing::new(TELEMETRY_RING_CAP),
            dgpu_mem_mhz: SeriesRing::new(TELEMETRY_RING_CAP),
            dgpu_temp: SeriesRing::new(TELEMETRY_RING_CAP),
            dgpu_power: SeriesRing::new(TELEMETRY_RING_CAP),
            dgpu_enc: SeriesRing::new(TELEMETRY_RING_CAP),
            dgpu_dec: SeriesRing::new(TELEMETRY_RING_CAP),
            igpu_util: SeriesRing::new(TELEMETRY_RING_CAP),
            igpu_act_mhz: SeriesRing::new(TELEMETRY_RING_CAP),
            igpu_temp: SeriesRing::new(TELEMETRY_RING_CAP),
            fan_cpu: SeriesRing::new(TELEMETRY_RING_CAP),
            fan_gpu: SeriesRing::new(TELEMETRY_RING_CAP),
            temp_cpu: SeriesRing::new(TELEMETRY_RING_CAP),
            temp_gpu: SeriesRing::new(TELEMETRY_RING_CAP),
            temp_pkg: SeriesRing::new(TELEMETRY_RING_CAP),
            temp_ssd: SeriesRing::new(TELEMETRY_RING_CAP),
            temp_mem: SeriesRing::new(TELEMETRY_RING_CAP),
            disk_read: BTreeMap::new(),
            disk_write: BTreeMap::new(),
            disk_read_bps: BTreeMap::new(),
            disk_write_bps: BTreeMap::new(),
            disk_busy: BTreeMap::new(),
            disk_await_ms: BTreeMap::new(),
            disk_read_total: SeriesRing::new(TELEMETRY_RING_CAP),
            disk_write_total: SeriesRing::new(TELEMETRY_RING_CAP),
            disk_last_seen: BTreeMap::new(),
            net_rx: BTreeMap::new(),
            net_tx: BTreeMap::new(),
            net_rx_total: SeriesRing::new(TELEMETRY_RING_CAP),
            net_tx_total: SeriesRing::new(TELEMETRY_RING_CAP),
            net_last_seen: BTreeMap::new(),
            battery_watts: SeriesRing::new(TELEMETRY_RING_CAP),
            latest: None,
            latest_mono_t: 0.0,
        }
    }
}

impl SharedTelemetryStore {
    pub fn record(&mut self, t: f64, snap: &TelemetrySnapshot) {
        if !t.is_finite() {
            return;
        }
        self.latest_mono_t = t;
        self.latest = Some(snap.clone());

        self.cpu_total.push(t, snap.cpu.total_pct);
        self.cpu_user.push(t, snap.cpu.user_pct);
        self.cpu_sys.push(t, snap.cpu.sys_pct);
        self.cpu_iowait.push(t, snap.cpu.iowait_pct);
        push_opt_ring(&mut self.cpu_mhz, t, snap.cpu.avg_mhz.map(|m| m / 1000.0));
        push_opt_ring(&mut self.cpu_temp, t, snap.cpu.temp_c);
        for (i, c) in snap.cpu.per_core.iter().enumerate() {
            let ring = self
                .cores
                .entry(i as u32)
                .or_insert_with(|| SeriesRing::new(TELEMETRY_RING_CAP));
            ring.push(t, c.total_pct);
        }

        let tot = snap.mem.total_bytes.max(1) as f64;
        self.mem_used
            .push(t, (snap.mem.used_bytes as f64) / tot * 100.0);
        let anon_b = if snap.mem.anon_bytes > 0 {
            snap.mem.anon_bytes
        } else {
            snap.mem.active_anon_bytes
        };
        let file_b = if snap.mem.file_bytes > 0 {
            snap.mem.file_bytes
        } else {
            snap.mem.active_file_bytes
        };
        self.mem_anon.push(t, (anon_b as f64) / tot * 100.0);
        self.mem_file.push(t, (file_b as f64) / tot * 100.0);
        self.mem_slab
            .push(t, (snap.mem.slab_bytes as f64) / tot * 100.0);
        self.mem_shmem
            .push(t, (snap.mem.shmem_bytes as f64) / tot * 100.0);
        const GIB_F: f64 = 1024.0 * 1024.0 * 1024.0;
        self.mem_used_gib
            .push(t, (snap.mem.used_bytes as f64) / GIB_F);
        self.mem_avail_gib
            .push(t, (snap.mem.available_bytes as f64) / GIB_F);
        self.mem_anon_gib.push(t, (anon_b as f64) / GIB_F);
        self.mem_file_gib.push(t, (file_b as f64) / GIB_F);
        self.mem_slab_gib
            .push(t, (snap.mem.slab_bytes as f64) / GIB_F);
        self.mem_shmem_gib
            .push(t, (snap.mem.shmem_bytes as f64) / GIB_F);
        push_opt_ring(&mut self.mem_psi_some, t, snap.mem.psi_some_avg10);
        push_opt_ring(&mut self.mem_psi_full, t, snap.mem.psi_full_avg10);
        push_opt_ring(&mut self.mem_swap_in_bps, t, snap.mem.swap_in_bps);
        push_opt_ring(&mut self.mem_swap_out_bps, t, snap.mem.swap_out_bps);
        self.mem_swap_used_gib
            .push(t, (snap.mem.swap_used_bytes as f64) / GIB_F);
        let reclaim_cache_b = snap
            .mem
            .cached_bytes
            .saturating_sub(snap.mem.shmem_bytes)
            .saturating_sub(snap.mem.dirty_bytes)
            .saturating_sub(snap.mem.writeback_bytes)
            .saturating_add(snap.mem.buffers_bytes)
            .saturating_add(snap.mem.sreclaimable_bytes);
        self.mem_reclaim_cache_gib
            .push(t, (reclaim_cache_b as f64) / GIB_F);

        if snap.dgpu.present {
            push_opt_ring(&mut self.dgpu_util, t, snap.dgpu.util_pct);
            let vram_pct = match (snap.dgpu.vram_used_bytes, snap.dgpu.vram_total_bytes) {
                (Some(u), Some(vt)) if vt > 0 => Some((u as f64) / (vt as f64) * 100.0),
                _ => snap.dgpu.mem_util_pct,
            };
            push_opt_ring(&mut self.dgpu_vram_pct, t, vram_pct);
            push_opt_ring(&mut self.dgpu_gr_mhz, t, snap.dgpu.gr_mhz.map(f64::from));
            push_opt_ring(&mut self.dgpu_mem_mhz, t, snap.dgpu.mem_mhz.map(f64::from));
            push_opt_ring(&mut self.dgpu_temp, t, snap.dgpu.temp_c);
            push_opt_ring(&mut self.dgpu_power, t, snap.dgpu.power_w);
            push_opt_ring(&mut self.dgpu_enc, t, snap.dgpu.enc_util_pct);
            push_opt_ring(&mut self.dgpu_dec, t, snap.dgpu.dec_util_pct);
        }

        if snap.igpu.present {
            push_opt_ring(
                &mut self.igpu_util,
                t,
                snap.igpu.render_busy_pct.or(snap.igpu.awake_pct),
            );
            push_opt_ring(&mut self.igpu_act_mhz, t, snap.igpu.act_mhz.map(f64::from));
            push_opt_ring(&mut self.igpu_temp, t, snap.igpu.temp_c);
        }

        let cpu_rpm = snap
            .fans
            .cpu_fan_rpm
            .or_else(|| snap.fans.rpms.get("cpu_fan").copied())
            .or_else(|| snap.fans.rpms.values().next().copied());
        let gpu_rpm = snap
            .fans
            .gpu_fan_rpm
            .or_else(|| snap.fans.rpms.get("gpu_fan").copied())
            .or_else(|| snap.fans.rpms.values().nth(1).copied());
        push_opt_ring(&mut self.fan_cpu, t, cpu_rpm.map(f64::from));
        push_opt_ring(&mut self.fan_gpu, t, gpu_rpm.map(f64::from));
        push_opt_ring(
            &mut self.temp_cpu,
            t,
            snap.fans.cpu_temp_c.or(snap.cpu.temp_c),
        );
        push_opt_ring(
            &mut self.temp_gpu,
            t,
            snap.fans.dgpu_temp_c.or(snap.dgpu.temp_c),
        );
        push_opt_ring(&mut self.temp_pkg, t, snap.cpu.temp_c);
        push_opt_ring(&mut self.temp_ssd, t, snap.fans.nvme_temp_c);
        push_opt_ring(
            &mut self.temp_mem,
            t,
            snap.fans.memory_temp_c.or(snap.mem.dimm_temp_c),
        );

        let mut total_disk_r = 0.0_f64;
        let mut total_disk_w = 0.0_f64;
        for d in &snap.disks {
            total_disk_r += d.read_bps;
            total_disk_w += d.write_bps;
            self.disk_last_seen.insert(d.name.clone(), t);
            self.disk_read
                .entry(d.name.clone())
                .or_insert_with(|| SeriesRing::new(TELEMETRY_RING_CAP))
                .push(t, d.read_bps / (1024.0 * 1024.0));
            self.disk_write
                .entry(d.name.clone())
                .or_insert_with(|| SeriesRing::new(TELEMETRY_RING_CAP))
                .push(t, d.write_bps / (1024.0 * 1024.0));
            self.disk_read_bps
                .entry(d.name.clone())
                .or_insert_with(|| SeriesRing::new(TELEMETRY_RING_CAP))
                .push(t, d.read_bps);
            self.disk_write_bps
                .entry(d.name.clone())
                .or_insert_with(|| SeriesRing::new(TELEMETRY_RING_CAP))
                .push(t, d.write_bps);
            self.disk_busy
                .entry(d.name.clone())
                .or_insert_with(|| SeriesRing::new(TELEMETRY_RING_CAP))
                .push(t, d.busy_pct);
            push_opt_ring(
                self.disk_await_ms
                    .entry(d.name.clone())
                    .or_insert_with(|| SeriesRing::new(TELEMETRY_RING_CAP)),
                t,
                d.await_ms,
            );
        }
        for stale in collect_stale_series_keys(&self.disk_last_seen, t) {
            self.disk_last_seen.remove(&stale);
            self.disk_read.remove(&stale);
            self.disk_write.remove(&stale);
            self.disk_read_bps.remove(&stale);
            self.disk_write_bps.remove(&stale);
            self.disk_busy.remove(&stale);
            self.disk_await_ms.remove(&stale);
        }
        self.disk_read_total.push(t, total_disk_r);
        self.disk_write_total.push(t, total_disk_w);

        let mut total_net_rx = 0.0_f64;
        let mut total_net_tx = 0.0_f64;
        for n in &snap.net {
            if !n.is_virtual {
                total_net_rx += n.rx_bps;
                total_net_tx += n.tx_bps;
            }
            self.net_last_seen.insert(n.iface.clone(), t);
            self.net_rx
                .entry(n.iface.clone())
                .or_insert_with(|| SeriesRing::new(TELEMETRY_RING_CAP))
                .push(t, n.rx_bps);
            self.net_tx
                .entry(n.iface.clone())
                .or_insert_with(|| SeriesRing::new(TELEMETRY_RING_CAP))
                .push(t, n.tx_bps);
        }
        for stale in collect_stale_series_keys(&self.net_last_seen, t) {
            self.net_last_seen.remove(&stale);
            self.net_rx.remove(&stale);
            self.net_tx.remove(&stale);
        }
        self.net_rx_total.push(t, total_net_rx);
        self.net_tx_total.push(t, total_net_tx);

        push_opt_ring(&mut self.battery_watts, t, snap.battery.power_w);
    }
}

fn collect_stale_series_keys(last_seen: &BTreeMap<String, f64>, now_t: f64) -> Vec<String> {
    let mut stale = Vec::new();
    let mut inactive: Vec<(f64, String)> = Vec::new();
    for (k, &seen_t) in last_seen {
        if now_t - seen_t > TRANSIENT_SERIES_TTL_S {
            stale.push(k.clone());
        } else if seen_t < now_t {
            inactive.push((seen_t, k.clone()));
        }
    }
    if inactive.len() > MAX_INACTIVE_SERIES_ENTRIES {
        inactive.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
        let excess = inactive.len() - MAX_INACTIVE_SERIES_ENTRIES;
        for (_, k) in inactive.into_iter().take(excess) {
            stale.push(k);
        }
    }
    stale
}

pub struct GuiBackendHub {
    cmd_tx: async_channel::Sender<GuiCommand>,
    pub want_processes: Arc<AtomicBool>,
    pub want_vmstat: Arc<AtomicBool>,
    pub sample_hz: Arc<AtomicU8>,
    sampling_paused: Arc<AtomicBool>,
    disk_scan_cancel: Arc<AtomicBool>,
    updates_cancel: Arc<AtomicBool>,
    updates_auto_checked: Arc<AtomicBool>,
    mem_history: Arc<std::sync::Mutex<MemHistory>>,
    telemetry_store: Arc<std::sync::Mutex<SharedTelemetryStore>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl GuiBackendHub {
    pub fn start(ev_tx: async_channel::Sender<GuiEvent>) -> Self {
        let (cmd_tx, cmd_rx) = async_channel::bounded::<GuiCommand>(128);
        let want_processes = Arc::new(AtomicBool::new(false));
        let want_vmstat = Arc::new(AtomicBool::new(false));
        let sample_hz = Arc::new(AtomicU8::new(1));
        let sampling_paused = Arc::new(AtomicBool::new(false));
        let disk_scan_cancel = Arc::new(AtomicBool::new(false));
        let updates_cancel = Arc::new(AtomicBool::new(false));
        let updates_auto_checked = Arc::new(AtomicBool::new(false));
        let mem_history = Arc::new(std::sync::Mutex::new(MemHistory::default()));
        let telemetry_store = Arc::new(std::sync::Mutex::new(SharedTelemetryStore::default()));

        let wp = Arc::clone(&want_processes);
        let wv = Arc::clone(&want_vmstat);
        let hz = Arc::clone(&sample_hz);
        let sp = Arc::clone(&sampling_paused);
        let dsc = Arc::clone(&disk_scan_cancel);
        let uc = Arc::clone(&updates_cancel);
        let mh = Arc::clone(&mem_history);
        let ts = Arc::clone(&telemetry_store);

        let join = std::thread::Builder::new()
            .name("asusius-bg".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .max_blocking_threads(4)
                    .thread_keep_alive(Duration::from_secs(1))
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(run_bg_loop(ev_tx, cmd_rx, wp, wv, hz, sp, dsc, uc, mh, ts));
            })
            .ok();

        Self {
            cmd_tx,
            want_processes,
            want_vmstat,
            sample_hz,
            sampling_paused,
            disk_scan_cancel,
            updates_cancel,
            updates_auto_checked,
            mem_history,
            telemetry_store,
            join,
        }
    }

    pub fn send(&self, cmd: GuiCommand) {
        if matches!(cmd, GuiCommand::CancelDiskScan) {
            self.disk_scan_cancel.store(true, Ordering::SeqCst);
        }
        if matches!(cmd, GuiCommand::CancelUpdates) {
            self.updates_cancel.store(true, Ordering::SeqCst);
        }
        let _ = self.cmd_tx.try_send(cmd);
    }

    pub fn set_page_demand(&self, want_procs: bool, want_vmstat: bool, sample_hz: u8) {
        self.want_processes.store(want_procs, Ordering::Relaxed);
        self.want_vmstat.store(want_vmstat, Ordering::Relaxed);
        self.sample_hz
            .store(sample_hz.clamp(1, 2), Ordering::Relaxed);
    }

    pub fn set_sampling_paused(&self, paused: bool) {
        self.sampling_paused.store(paused, Ordering::Relaxed);
    }

    pub fn claim_initial_updates_check(&self) -> bool {
        self.updates_auto_checked
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn telemetry_store(&self) -> Arc<std::sync::Mutex<SharedTelemetryStore>> {
        Arc::clone(&self.telemetry_store)
    }

    pub fn latest_telemetry(&self) -> Option<TelemetrySnapshot> {
        self.telemetry_store
            .lock()
            .ok()
            .and_then(|s| s.latest.clone())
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
        self.updates_cancel.store(true, Ordering::SeqCst);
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

static SIM_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct OwnedSimDir(PathBuf);

impl OwnedSimDir {
    fn create(prefix: &str) -> std::io::Result<Self> {
        let seq = SIM_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for OwnedSimDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct BackendCtx {
    sysfs: SysfsBackend,
    sys_bus: SharedBusCell,
    dbus: tokio::sync::OnceCell<Option<ZbusTransport>>,
    fake_dbus: Option<Arc<MockDbusTransport>>,
    sock_path: PathBuf,
    sim_config_path: Option<PathBuf>,
    sim_state_dir: Option<PathBuf>,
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
    updates_cancel: Arc<AtomicBool>,
    fake_gpu_status: std::sync::Mutex<GpuStatus>,
    sysfs_pending_gpu_mode: std::sync::Mutex<Option<GpuMode>>,
    in_flight_updates: AtomicBool,
    in_flight_services: AtomicBool,
    in_flight_upower: AtomicBool,
    in_flight_display: AtomicBool,
    in_flight_caps: AtomicBool,
    in_flight_culprits: AtomicBool,
    in_flight_gpu_status: AtomicBool,
    in_flight_power_fw: AtomicBool,
    in_flight_kbd: AtomicBool,
    in_flight_fans: AtomicBool,
    latest_fans_fetch: std::sync::Mutex<Option<(Profile, u64)>>,
    latest_upower_fetch: std::sync::Mutex<Option<(HistoryRange, Option<String>, u64)>>,
}

impl BackendCtx {
    fn is_simulated(&self) -> bool {
        self.use_fake_world || self.sysfs.is_fake()
    }

    fn effective_config_path(&self) -> PathBuf {
        self.sim_config_path.clone().unwrap_or_else(config_path)
    }

    fn effective_state_dir(&self) -> PathBuf {
        self.sim_state_dir.clone().unwrap_or_else(state_dir)
    }

    fn effective_updates_history_path(&self) -> PathBuf {
        if let Some(ref st) = self.sim_state_dir {
            st.join("updates-history.jsonl")
        } else {
            default_updates_history_path()
        }
    }

    async fn dbus(&self) -> Option<&ZbusTransport> {
        if self.is_simulated() {
            return None;
        }
        self.dbus
            .get_or_init(|| async { ZbusTransport::from_shared_bus(&self.sys_bus).await.ok() })
            .await
            .as_ref()
    }

    async fn dbus_transport(&self) -> Option<&dyn DbusTransport> {
        if let Some(ref fake) = self.fake_dbus {
            return Some(fake.as_ref());
        }
        self.dbus().await.map(|z| z as &dyn DbusTransport)
    }
}

struct InFlightGuard<'a>(&'a AtomicBool);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn try_enter<'a>(flag: &'a AtomicBool) -> Option<InFlightGuard<'a>> {
    flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .ok()
        .map(|_| InFlightGuard(flag))
}

fn synthesize_daemon_status(sysfs: &SysfsBackend) -> DaemonStatus {
    let dgpu_active = sysfs
        .display_devices()
        .into_iter()
        .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"))
        .and_then(|d| asusius_sys::sysfs::read_trimmed(&d.dir.join("power/runtime_status")))
        .is_some_and(|s| s == "active");
    DaemonStatus {
        running: false,
        pid: 0,
        version: env!("CARGO_PKG_VERSION").to_string(),
        profile: sysfs.get_profile().ok().map(|p| p.as_str().to_string()),
        battery_threshold: sysfs.get_battery_threshold().ok(),
        dgpu_active,
        ..Default::default()
    }
}

async fn subscribe_ipc_loop(sock_path: PathBuf, ev_tx: async_channel::Sender<GuiEvent>) {
    let mut backoff_s = 0.5_f64;
    loop {
        if !sock_path.exists() {
            tokio::time::sleep(Duration::from_secs_f64(backoff_s)).await;
            backoff_s = (backoff_s * 1.5).min(8.0);
            continue;
        }
        match UnixStream::connect(&sock_path).await {
            Ok(stream) => {
                backoff_s = 0.5;
                let (rd, mut wr) = stream.into_split();
                let req = IpcRequest {
                    v: 1,
                    id: "gui-sub".into(),
                    op: IpcOp::Subscribe,
                    params: serde_json::json!({}),
                };
                if let Ok(line) = serde_json::to_string(&req) {
                    let msg = format!("{line}\n");
                    if wr.write_all(msg.as_bytes()).await.is_err() || wr.flush().await.is_err() {
                        tokio::time::sleep(Duration::from_secs_f64(backoff_s)).await;
                        continue;
                    }
                }
                let mut lines = BufReader::new(rd).lines();
                // First line is the Subscribe ack.
                let _ = lines.next_line().await;
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Ok(ev) = serde_json::from_str::<IpcEvent>(&line) {
                        let _ = ev_tx.try_send(GuiEvent::IpcPush(ev));
                    }
                }
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_secs_f64(backoff_s)).await;
                backoff_s = (backoff_s * 2.0).min(8.0);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_bg_loop(
    ev_tx: async_channel::Sender<GuiEvent>,
    cmd_rx: async_channel::Receiver<GuiCommand>,
    want_processes: Arc<AtomicBool>,
    want_vmstat: Arc<AtomicBool>,
    sample_hz: Arc<AtomicU8>,
    sampling_paused: Arc<AtomicBool>,
    disk_scan_cancel: Arc<AtomicBool>,
    updates_cancel: Arc<AtomicBool>,
    mem_history: Arc<std::sync::Mutex<MemHistory>>,
    telemetry_store: Arc<std::sync::Mutex<SharedTelemetryStore>>,
) {
    let env_sysfs = SysfsBackend::from_env();
    let use_fake_world = std::env::var_os("ASUSIUS_FAKE_WORLD").is_some();
    let _sim_dir = if use_fake_world || env_sysfs.is_fake() {
        OwnedSimDir::create("asusius-sim").ok()
    } else {
        None
    };
    let sysfs = if use_fake_world && !env_sysfs.is_fake() {
        if let Some(ref sd) = _sim_dir {
            let sim_sys = sd.path().join("sys");
            let _ = populate_fake_world_root(&sim_sys);
            SysfsBackend::with_simulated_root(sim_sys).unwrap_or(env_sysfs)
        } else {
            env_sysfs
        }
    } else {
        env_sysfs
    };
    let (sock_path, status_path, sim_config_path, sim_state_dir) = match _sim_dir.as_ref() {
        Some(sd) if use_fake_world || sysfs.is_fake() => {
            let cfg_override = if use_fake_world || std::env::var_os("ASUSIUS_CONFIG_DIR").is_none()
            {
                Some(sd.path().join("config/config.json"))
            } else {
                None
            };
            let state_override =
                if use_fake_world || std::env::var_os("ASUSIUS_STATE_DIR").is_none() {
                    Some(sd.path().join("state"))
                } else {
                    None
                };
            (
                sd.path().join("run/ipc.sock"),
                sd.path().join("run/status.json"),
                cfg_override,
                state_override,
            )
        }
        _ => (
            runtime_dir().join("ipc.sock"),
            runtime_dir().join("status.json"),
            None,
            None,
        ),
    };
    let fake_dbus = (use_fake_world || sysfs.is_fake()).then(|| {
        let mock = Arc::new(MockDbusTransport::default());
        if let Ok(p) = sysfs.get_profile() {
            if let Ok(mut guard) = mock.profile.lock() {
                *guard = p;
            }
        }
        if let Ok(limit) = sysfs.get_battery_threshold() {
            if let Ok(mut guard) = mock.threshold.lock() {
                *guard = limit;
            }
        }
        if let Ok((lvl, max_lvl)) = sysfs.get_kbd_brightness() {
            if let Ok(mut guard) = mock.kbd_brightness.lock() {
                *guard = (lvl, max_lvl);
            }
        }
        mock
    });
    let mut fake_world = use_fake_world.then(|| FakeWorld::new(FakeWorldMode::Normal));
    let allow_smi_fallback = !use_fake_world && !sysfs.is_fake();
    let sampler = Arc::new(std::sync::Mutex::new(TelemetrySampler::with_nvml(
        sysfs.clone(),
        Box::new(IpcNvmlProvider::new(sock_path.clone(), allow_smi_fallback)),
        None,
    )));
    let proc_state = Arc::new(std::sync::Mutex::new((
        ProcessWalker::new(),
        AppMemoryTracker::new(std::process::id(), Some(crate::theme::APP_ID.to_string())),
    )));
    let in_flight_sample = Arc::new(AtomicBool::new(false));
    let in_flight_procs = Arc::new(AtomicBool::new(false));
    let mut had_processes = false;

    let info = match &fake_world {
        Some(fw) => fw.static_info(),
        None => {
            let s_arc = Arc::clone(&sampler);
            tokio::task::spawn_blocking(move || {
                s_arc
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .read_static_info()
            })
            .await
            .unwrap_or_default()
        }
    };
    let _ = ev_tx.send(GuiEvent::StaticInfo(Box::new(info))).await;

    let mut last_sent_status: Option<DaemonStatus> = None;
    if !use_fake_world && !sysfs.is_fake() {
        if let Ok(raw) = std::fs::read_to_string(&status_path) {
            if let Ok(st) = serde_json::from_str::<DaemonStatus>(&raw) {
                last_sent_status = Some(st.clone());
                let _ = ev_tx.send(GuiEvent::DaemonStatus(Box::new(st))).await;
            }
        }
    }
    if last_sent_status.is_none() {
        let synth = synthesize_daemon_status(&sysfs);
        last_sent_status = Some(synth.clone());
        let _ = ev_tx.send(GuiEvent::DaemonStatus(Box::new(synth))).await;
    }

    let sys_bus = new_shared_bus();
    let session_bus = new_shared_bus();
    let ctx = Arc::new(BackendCtx {
        services_real: SystemdDbusServices::with_shared_buses(
            sysfs.root().to_path_buf(),
            Arc::clone(&sys_bus),
            Arc::clone(&session_bus),
        ),
        services_fake: FakeServicesBackend::default(),
        display_real: MutterDisplayConfig::with_shared_bus(Arc::clone(&session_bus)),
        display_fake: FakeDisplayConfig::default(),
        upower_real: UPowerDbus::with_shared_bus(Arc::clone(&sys_bus)),
        upower_fake: FakeUPower::default(),
        updates_real: SystemUpdatesRunner::default(),
        updates_fake: FakeUpdatesRunner::default(),
        sysfs: sysfs.clone(),
        sys_bus,
        dbus: tokio::sync::OnceCell::new(),
        fake_dbus,
        sock_path: sock_path.clone(),
        sim_config_path,
        sim_state_dir,
        use_fake_world,
        disk_scan_cancel,
        updates_cancel,
        fake_gpu_status: std::sync::Mutex::new(GpuStatus {
            mode: GpuMode::Hybrid,
            supported: vec![GpuMode::Integrated, GpuMode::Hybrid, GpuMode::Smart],
            pending_mode: None,
            pending_action: None,
            dgpu_power: Some("suspended".into()),
            backend: GpuBackend::Cardwire,
        }),
        sysfs_pending_gpu_mode: std::sync::Mutex::new(None),
        in_flight_updates: AtomicBool::new(false),
        in_flight_services: AtomicBool::new(false),
        in_flight_upower: AtomicBool::new(false),
        in_flight_display: AtomicBool::new(false),
        in_flight_caps: AtomicBool::new(false),
        in_flight_culprits: AtomicBool::new(false),
        in_flight_gpu_status: AtomicBool::new(false),
        in_flight_power_fw: AtomicBool::new(false),
        in_flight_kbd: AtomicBool::new(false),
        in_flight_fans: AtomicBool::new(false),
        latest_fans_fetch: std::sync::Mutex::new(None),
        latest_upower_fetch: std::sync::Mutex::new(None),
    });

    let sub_task = if !use_fake_world && !sysfs.is_fake() {
        Some(tokio::spawn(subscribe_ipc_loop(
            sock_path.clone(),
            ev_tx.clone(),
        )))
    } else {
        None
    };

    let mono_start = Instant::now();
    let mut tick_count: u64 = 0;
    let mut ipc_backoff_until: f64 = 0.0;
    let mut ipc_backoff_s: f64 = 0.5;
    let mut last_proc_poll: f64 = 0.0;
    let last_gpu_snap: SharedGpuSnap =
        Arc::new(std::sync::Mutex::new((Vec::new(), None, Vec::new())));
    let mut ticker = tokio::time::interval(Duration::from_millis(500));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Ok(cmd) = cmd else { break; };
                if matches!(cmd, GuiCommand::Shutdown) {
                    break;
                }
                if matches!(cmd, GuiCommand::RefreshProcesses) {
                    let now = now_s();
                    last_proc_poll = now;
                    spawn_collect_processes(
                        Arc::clone(&ctx),
                        Arc::clone(&proc_state),
                        Arc::clone(&in_flight_procs),
                        now,
                        Arc::clone(&last_gpu_snap),
                        ev_tx.clone(),
                    );
                    continue;
                }
                let c = Arc::clone(&ctx);
                let tx = ev_tx.clone();
                tokio::spawn(async move {
                    handle_command(cmd, &c, &tx).await;
                });
            }
            _ = ticker.tick() => {
                tick_count = tick_count.saturating_add(1);
                if sampling_paused.load(Ordering::Relaxed) {
                    continue;
                }
                let hz = sample_hz.load(Ordering::Relaxed).max(1);
                if hz == 1 && !tick_count.is_multiple_of(2) {
                    continue;
                }
                let now = now_s();
                let mono_t = mono_start.elapsed().as_secs_f64();
                let vmstat = want_vmstat.load(Ordering::Relaxed);
                let record_mem_hist = hz == 1 || tick_count.is_multiple_of(2);
                match &mut fake_world {
                    Some(fw) => {
                        let mut snap = fw.advance(now);
                        if let Ok(lim) = sysfs.get_battery_threshold() {
                            snap.battery.charge_limit = Some(lim);
                        }
                        if let Ok(mut store) = telemetry_store.lock() {
                            store.record(mono_t, &snap);
                        }
                        if record_mem_hist {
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
                        if let Ok(mut g) = last_gpu_snap.lock() {
                            *g = (
                                snap.dgpu.processes.clone(),
                                snap.dgpu.util_pct,
                                snap.igpu.clients.clone(),
                            );
                        }
                        let _ = ev_tx.try_send(GuiEvent::Telemetry(Box::new(snap)));
                    }
                    None => {
                        if in_flight_sample
                            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                        {
                            let s_arc = Arc::clone(&sampler);
                            let _in_fl_guard = ResetFlag(Arc::clone(&in_flight_sample));
                            let ts_arc = Arc::clone(&telemetry_store);
                            let mh_arc = Arc::clone(&mem_history);
                            let lg_arc = Arc::clone(&last_gpu_snap);
                            let tx = ev_tx.clone();
                            let do_slow = tick_count % 4 == 2;
                            tokio::task::spawn_blocking(move || {
                                let _guard = _in_fl_guard;
                                let snap = s_arc
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .sample(now, vmstat, do_slow);
                                if let Ok(mut store) = ts_arc.lock() {
                                    store.record(mono_t, &snap);
                                }
                                if record_mem_hist {
                                    if let Ok(mut mh) = mh_arc.lock() {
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
                                if let Ok(mut g) = lg_arc.lock() {
                                    *g = (
                                        snap.dgpu.processes.clone(),
                                        snap.dgpu.util_pct,
                                        snap.igpu.clients.clone(),
                                    );
                                }
                                let _ = tx.try_send(GuiEvent::Telemetry(Box::new(snap)));
                            });
                        }
                    }
                }

                if want_processes.load(Ordering::Relaxed) {
                    had_processes = true;
                    if (now - last_proc_poll) >= 2.0 {
                        last_proc_poll = now;
                        spawn_collect_processes(
                            Arc::clone(&ctx),
                            Arc::clone(&proc_state),
                            Arc::clone(&in_flight_procs),
                            now,
                            Arc::clone(&last_gpu_snap),
                            ev_tx.clone(),
                        );
                    }
                } else if had_processes {
                    had_processes = false;
                    if let Ok(mut ps) = proc_state.try_lock() {
                        *ps = (
                            ProcessWalker::new(),
                            AppMemoryTracker::new(
                                std::process::id(),
                                Some(crate::theme::APP_ID.to_string()),
                            ),
                        );
                    }
                    asusius_sys::mem::trim_heap();
                }

                if tick_count.is_multiple_of(2) {
                    let mut emitted = false;
                    if now >= ipc_backoff_until && sock_path.exists() {
                        match query_daemon_status(&sock_path).await {
                            Ok(st) => {
                                ipc_backoff_s = 0.5;
                                last_sent_status = Some(st.clone());
                                let _ = ev_tx.try_send(GuiEvent::DaemonStatus(Box::new(st)));
                                emitted = true;
                            }
                            Err(_) => {
                                ipc_backoff_until = now + ipc_backoff_s;
                                ipc_backoff_s = (ipc_backoff_s * 2.0).min(8.0);
                            }
                        }
                    }
                    if !emitted {
                        if let Ok(raw) = std::fs::read_to_string(&status_path) {
                            if let Ok(st) = serde_json::from_str::<DaemonStatus>(&raw) {
                                last_sent_status = Some(st.clone());
                                let _ = ev_tx.try_send(GuiEvent::DaemonStatus(Box::new(st)));
                                emitted = true;
                            }
                        }
                    }
                    if !emitted {
                        let synth = synthesize_daemon_status(&sysfs);
                        if last_sent_status.as_ref() != Some(&synth) {
                            last_sent_status = Some(synth.clone());
                            let _ = ev_tx.try_send(GuiEvent::DaemonStatus(Box::new(synth)));
                        }
                    }
                }
            }
        }
    }
    if let Some(t) = sub_task {
        t.abort();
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
    let (abs, val_str) = ctx
        .sysfs
        .armoury_attr_write_pair(name, value)
        .map_err(|e| e.to_string())?;
    let st_dir = ctx.effective_state_dir();
    if ctx.sysfs.is_fake() {
        ctx.sysfs
            .set_attribute(name, value)
            .map_err(|e| e.to_string())?;
        if KNOWN_ARMOURY_ATTRS.contains(&name) {
            let _ = update_hardware_state(&st_dir, |st| {
                st.armoury_attrs.insert(name.to_string(), value);
            });
        }
        return Ok(());
    }
    match ctx.sysfs.set_attribute(name, value) {
        Ok(()) => {
            if KNOWN_ARMOURY_ATTRS.contains(&name) {
                let _ = update_hardware_state(&st_dir, |st| {
                    st.armoury_attrs.insert(name.to_string(), value);
                });
            }
            return Ok(());
        }
        Err(asusius_core::AsusiusError::PrivilegeRequired(_)) => {}
        Err(e) => return Err(e.to_string()),
    }
    if let Some(d) = ctx.dbus().await {
        if asusd_is_running(d).await && d.set_platform_attr(name, value).await.is_ok() {
            if KNOWN_ARMOURY_ATTRS.contains(&name) {
                let _ = update_hardware_state(&st_dir, |st| {
                    st.armoury_attrs.insert(name.to_string(), value);
                });
            }
            return Ok(());
        }
    }
    write_via_helper_async(&[(abs, val_str)], None, true)
        .await
        .map_err(|e| e.to_string())?;
    if KNOWN_ARMOURY_ATTRS.contains(&name) {
        let _ = update_hardware_state(&st_dir, |st| {
            st.armoury_attrs.insert(name.to_string(), value);
        });
    }
    Ok(())
}

async fn write_kbd_effect_sysfs(
    ctx: &BackendCtx,
    st_dir: &Path,
    fx: &KbdEffect,
) -> Result<(), String> {
    let mode_str = fx.to_tuf_rgb_mode(true).map_err(|e| e.to_string())?;
    match ctx.sysfs.set_kbd_effect_sysfs(fx, true) {
        Ok(()) => {
            let _ = update_hardware_state(st_dir, |st| {
                st.kbd_rgb_mode = Some(mode_str);
            });
            Ok(())
        }
        Err(asusius_core::AsusiusError::PrivilegeRequired(_)) => {
            let pair = ctx
                .sysfs
                .kbd_rgb_mode_write_pair(&mode_str)
                .map_err(|e| e.to_string())?;
            write_via_helper_async(&[pair], None, true)
                .await
                .map_err(|e| e.to_string())?;
            let _ = update_hardware_state(st_dir, |st| {
                st.kbd_rgb_mode = Some(mode_str);
            });
            Ok(())
        }
        Err(e) => Err(e.to_string()),
    }
}

async fn write_kbd_state_sysfs(
    ctx: &BackendCtx,
    st_dir: &Path,
    first: &KbdPowerZoneState,
) -> Result<(), String> {
    let raw = first.to_tuf_rgb_state(true);
    match ctx.sysfs.set_kbd_rgb_state_sysfs(&raw) {
        Ok(()) => {
            let _ = update_hardware_state(st_dir, |st| {
                st.kbd_rgb_state = Some(raw);
            });
            Ok(())
        }
        Err(asusius_core::AsusiusError::PrivilegeRequired(_)) => {
            let pair = ctx
                .sysfs
                .kbd_rgb_state_write_pair(&raw)
                .map_err(|e| e.to_string())?;
            write_via_helper_async(&[pair], None, true)
                .await
                .map_err(|e| e.to_string())?;
            let _ = update_hardware_state(st_dir, |st| {
                st.kbd_rgb_state = Some(raw);
            });
            Ok(())
        }
        Err(e) => Err(e.to_string()),
    }
}

type SharedGpuSnap =
    Arc<std::sync::Mutex<(Vec<NvmlProcessEntry>, Option<f64>, Vec<DrmClientEntry>)>>;

struct ResetFlag(Arc<AtomicBool>);

impl Drop for ResetFlag {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn spawn_collect_processes(
    ctx: Arc<BackendCtx>,
    proc_state: Arc<std::sync::Mutex<(ProcessWalker, AppMemoryTracker)>>,
    in_flight: Arc<AtomicBool>,
    now: f64,
    last_gpu_snap: SharedGpuSnap,
    ev_tx: async_channel::Sender<GuiEvent>,
) {
    if in_flight
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let _in_fl_guard = ResetFlag(in_flight);
    tokio::task::spawn_blocking(move || {
        let _guard = _in_fl_guard;
        let (dgpu_procs, dgpu_util, igpu_clients) = last_gpu_snap
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut ps = proc_state.lock().unwrap_or_else(|e| e.into_inner());
        let (walker, app_tracker) = &mut *ps;
        collect_and_send_processes(
            &ctx,
            walker,
            app_tracker,
            now,
            &dgpu_procs,
            dgpu_util,
            &igpu_clients,
            &ev_tx,
        );
    });
}

#[allow(clippy::too_many_arguments)]
fn collect_and_send_processes(
    ctx: &BackendCtx,
    walker: &mut ProcessWalker,
    app_tracker: &mut AppMemoryTracker,
    now: f64,
    latest_dgpu_procs: &[NvmlProcessEntry],
    latest_dgpu_util: Option<f64>,
    latest_igpu_clients: &[DrmClientEntry],
    ev_tx: &async_channel::Sender<GuiEvent>,
) {
    let mut procs = if ctx.use_fake_world {
        vec![
            ProcEntry {
                pid: 1001,
                ppid: 1,
                start: 100,
                name: "asusiusd".into(),
                cmdline: "asusiusd".into(),
                uid: Some(1000),
                rss_bytes: 7 * 1024 * 1024,
                private_bytes: 5 * 1024 * 1024,
                shared_bytes: 2 * 1024 * 1024,
                cpu_pct: 0.1,
                state: 'S',
                threads: 2,
                swap_bytes: Some(0),
                io_read_bytes: Some(4096),
                io_write_bytes: Some(0),
                app: Some("Asusius Daemon".into()),
                unit: Some("asusiusd.service".into()),
                kthread: false,
                ..Default::default()
            },
            ProcEntry {
                pid: 1002,
                ppid: 1,
                start: 110,
                name: "gnome-shell".into(),
                cmdline: "/usr/bin/gnome-shell".into(),
                uid: Some(1000),
                rss_bytes: 180 * 1024 * 1024,
                private_bytes: 140 * 1024 * 1024,
                shared_bytes: 40 * 1024 * 1024,
                cpu_pct: 3.2,
                state: 'S',
                threads: 8,
                swap_bytes: Some(0),
                io_read_bytes: Some(0),
                io_write_bytes: Some(0),
                app: Some("GNOME Shell".into()),
                unit: Some("org.gnome.Shell@wayland.service".into()),
                kthread: false,
                ..Default::default()
            },
            ProcEntry {
                pid: 1003,
                ppid: 1002,
                start: 120,
                name: "firefox".into(),
                cmdline: "/usr/lib/firefox/firefox".into(),
                uid: Some(1000),
                rss_bytes: 340 * 1024 * 1024,
                private_bytes: 290 * 1024 * 1024,
                shared_bytes: 50 * 1024 * 1024,
                cpu_pct: 2.1,
                state: 'S',
                threads: 16,
                swap_bytes: Some(0),
                io_read_bytes: Some(0),
                io_write_bytes: Some(0),
                app: Some("Firefox".into()),
                unit: Some("app-firefox.scope".into()),
                kthread: false,
                ..Default::default()
            },
            ProcEntry {
                pid: 1004,
                ppid: 1002,
                start: 130,
                name: "code".into(),
                cmdline: "/usr/share/code/code".into(),
                uid: Some(1000),
                rss_bytes: 290 * 1024 * 1024,
                private_bytes: 250 * 1024 * 1024,
                shared_bytes: 40 * 1024 * 1024,
                cpu_pct: 1.4,
                state: 'S',
                threads: 12,
                swap_bytes: Some(0),
                io_read_bytes: Some(0),
                io_write_bytes: Some(0),
                app: Some("Visual Studio Code".into()),
                unit: Some("app-code.scope".into()),
                kthread: false,
                ..Default::default()
            },
        ]
    } else {
        walker.walk(ctx.sysfs.root(), now)
    };
    if !latest_dgpu_procs.is_empty() || !latest_igpu_clients.is_empty() {
        let dgpu_n = latest_dgpu_procs.len();
        let mut vram_by_pid: BTreeMap<u32, u64> = BTreeMap::new();
        for gp in latest_dgpu_procs {
            if let Some(vb) = gp.vram_bytes {
                *vram_by_pid.entry(gp.pid).or_insert(0) += vb;
            }
        }
        let mut igpu_by_pid: BTreeMap<u32, f64> = BTreeMap::new();
        for ic in latest_igpu_clients {
            let cur = igpu_by_pid.entry(ic.pid).or_insert(0.0);
            if ic.render_pct > *cur {
                *cur = ic.render_pct;
            }
        }
        for pr in &mut procs {
            if let Some(&vb) = vram_by_pid.get(&pr.pid) {
                pr.gpu_mem_bytes = Some(vb);
                if dgpu_n == 1 {
                    pr.gpu_util_pct = latest_dgpu_util;
                }
            }
            if let Some(&pct) = igpu_by_pid.get(&pr.pid) {
                if pr.gpu_util_pct.is_none_or(|v| pct > v) {
                    pr.gpu_util_pct = Some(pct);
                }
            }
        }
    }
    app_tracker.observe(&procs);
    let apps = app_tracker.rows().to_vec();
    let _ = ev_tx.try_send(GuiEvent::Processes { procs, apps });
    asusius_sys::mem::trim_heap();
}

async fn handle_command(
    cmd: GuiCommand,
    ctx: &BackendCtx,
    ev_tx: &async_channel::Sender<GuiEvent>,
) {
    match cmd {
        GuiCommand::SetProfile(p) => {
            let st_dir = ctx.effective_state_dir();
            let mut dbus_used = false;
            let res = if ctx.is_simulated() {
                let r = ctx.sysfs.set_profile(p);
                if let Some(d) = ctx.dbus_transport().await {
                    let _ = d.set_profile(p).await;
                }
                r
            } else {
                // Prefer passwordless D-Bus (ppd -> asusd) directly without gating on asusd_is_running.
                let dbus_ok = if let Some(d) = ctx.dbus().await {
                    d.set_profile(p).await.is_ok()
                } else {
                    false
                };
                if dbus_ok {
                    dbus_used = true;
                    Ok(())
                } else {
                    match ctx.sysfs.set_profile(p) {
                        Ok(()) => Ok(()),
                        Err(
                            asusius_core::AsusiusError::PrivilegeRequired(_)
                            | asusius_core::AsusiusError::BackendUnavailable(_),
                        ) => match ctx.sysfs.profile_write_pair(p) {
                            Ok(pair) => write_via_helper_async(&[pair], None, true).await,
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(e),
                    }
                }
            };
            if res.is_ok() {
                let _ = update_hardware_state(&st_dir, |st| {
                    st.profile = Some(p);
                });
                let ev = IpcEvent::new(
                    asusius_core::ipc::IpcEventKind::ProfileChanged,
                    now_s(),
                    serde_json::json!({"profile": p.as_str()}),
                );
                let _ = ev_tx.send(GuiEvent::IpcPush(ev)).await;
                if !ctx.is_simulated() && ctx.sock_path.exists() {
                    let _ = send_ipc_op(
                        &ctx.sock_path,
                        IpcOp::SetProfile,
                        serde_json::json!({
                            "profile": p.as_str(),
                            "already_applied": dbus_used || ctx.sysfs.get_profile().ok() == Some(p),
                        }),
                    )
                    .await;
                    if let Ok(st) = query_daemon_status(&ctx.sock_path).await {
                        let _ = ev_tx.send(GuiEvent::DaemonStatus(Box::new(st))).await;
                    }
                }
            } else if !ctx.is_simulated() && ctx.sock_path.exists() {
                if let Ok(st) = query_daemon_status(&ctx.sock_path).await {
                    let _ = ev_tx.send(GuiEvent::DaemonStatus(Box::new(st))).await;
                }
            }
            notify_res(
                ev_tx,
                res.map(|()| format!("Profile set to {}", p.cli_name()))
                    .map_err(|e| e.to_string()),
            )
            .await;
        }
        GuiCommand::SetChargeLimit(pct) => {
            let st_dir = ctx.effective_state_dir();
            clear_one_shot_charge_state(&st_dir);
            let mut dbus_used = false;
            let res = if ctx.is_simulated() {
                let r = ctx.sysfs.set_battery_threshold(pct);
                if let Some(d) = ctx.dbus_transport().await {
                    let _ = d.set_battery_threshold(pct).await;
                }
                r
            } else {
                match ctx.sysfs.set_battery_threshold(pct) {
                    Ok(()) => Ok(()),
                    Err(asusius_core::AsusiusError::PrivilegeRequired(_)) => {
                        let asusd_ok = if let Some(d) = ctx.dbus().await {
                            if asusd_is_running(d).await
                                && d.set_battery_threshold(pct).await.is_ok()
                            {
                                dbus_used = true;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if asusd_ok {
                            Ok(())
                        } else {
                            match ctx.sysfs.battery_threshold_write_pair(pct) {
                                Ok(pair) => write_via_helper_async(&[pair], None, true).await,
                                Err(e) => Err(e),
                            }
                        }
                    }
                    Err(e) => Err(e),
                }
            };
            if res.is_ok() {
                let _ = update_hardware_state(&st_dir, |st| {
                    st.battery_limit = Some(pct);
                });
            }
            if res.is_ok() && !ctx.is_simulated() && ctx.sock_path.exists() && !dbus_used {
                let _ = send_ipc_op(&ctx.sock_path, IpcOp::Reload, serde_json::json!({})).await;
            }
            notify_res(
                ev_tx,
                res.map(|()| format!("Charge limit set to {pct}%"))
                    .map_err(|e| e.to_string()),
            )
            .await;
        }
        GuiCommand::OneShotFullCharge => {
            let st_dir = ctx.effective_state_dir();
            let now_s = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let existing = load_one_shot_charge_state(&st_dir);
            let asusd_on = if let Some(d) = ctx.dbus().await {
                asusd_is_running(d).await
            } else {
                false
            };
            let hw_cur = ctx.sysfs.get_battery_threshold().ok();
            let hw_cur = if hw_cur.is_some() {
                hw_cur
            } else if let Some(d) = ctx.dbus_transport().await {
                d.get_battery_threshold().await.ok()
            } else {
                None
            };
            let prev_baseline = hw_cur.filter(|&v| v < 100);
            let mut saved_new = false;
            if let Some(prev) = prev_baseline {
                if asusd_on {
                    if let Some(d) = ctx.dbus().await {
                        // Sync optional asusd base threshold before OneShotFullCharge.
                        let _ = d.set_battery_threshold(prev).await;
                    }
                }
                if save_one_shot_charge_state(
                    &st_dir,
                    &OneShotChargeState {
                        version: 1,
                        restore_limit: prev,
                        started_ts: now_s,
                        saw_hundred: false,
                    },
                )
                .is_ok()
                {
                    saved_new = true;
                }
            }
            let restore_target =
                prev_baseline.or_else(|| existing.as_ref().map(|e| e.restore_limit));
            let res = if ctx.is_simulated() {
                if let Some(d) = ctx.dbus_transport().await {
                    let r = d.one_shot_full_charge().await.map_err(|e| e.to_string());
                    if r.is_ok() {
                        let _ = ctx.sysfs.set_battery_threshold(100);
                    }
                    r
                } else {
                    ctx.sysfs
                        .set_battery_threshold(100)
                        .map_err(|e| e.to_string())
                }
            } else if asusd_on {
                if let Some(d) = ctx.dbus().await {
                    d.one_shot_full_charge().await.map_err(|e| e.to_string())
                } else {
                    Err("optional asusd disconnected".into())
                }
            } else {
                match ctx.sysfs.set_battery_threshold(100) {
                    Ok(()) => Ok(()),
                    Err(asusius_core::AsusiusError::PrivilegeRequired(_)) => {
                        match ctx.sysfs.battery_threshold_write_pair(100) {
                            Ok(pair) => write_via_helper_async(&[pair], None, true)
                                .await
                                .map_err(|e| e.to_string()),
                            Err(e) => Err(e.to_string()),
                        }
                    }
                    Err(e) => Err(e.to_string()),
                }
            };
            if res.is_err() && saved_new && existing.is_none() {
                clear_one_shot_charge_state(&st_dir);
            }
            if res.is_ok() && !ctx.is_simulated() && ctx.sock_path.exists() {
                let _ = send_ipc_op(&ctx.sock_path, IpcOp::Reload, serde_json::json!({})).await;
            }
            let ok_msg = match restore_target {
                Some(lim) => {
                    format!("One-shot 100% charge enabled (will return to {lim}% afterwards)")
                }
                None => "One-shot 100% charge enabled".to_string(),
            };
            notify_res(ev_tx, res.map(|()| ok_msg)).await;
        }
        GuiCommand::SetKbdBrightness(lvl) => {
            let st_dir = ctx.effective_state_dir();
            let res = if ctx.is_simulated() {
                let r = ctx.sysfs.set_kbd_brightness(lvl);
                if let Some(d) = ctx.dbus_transport().await {
                    let _ = d.set_kbd_brightness(lvl).await;
                }
                r
            } else {
                match ctx.sysfs.set_kbd_brightness(lvl) {
                    Ok(()) => Ok(()),
                    Err(asusius_core::AsusiusError::PrivilegeRequired(_)) => {
                        let asusd_ok = if let Some(d) = ctx.dbus().await {
                            asusd_is_running(d).await && d.set_kbd_brightness(lvl).await.is_ok()
                        } else {
                            false
                        };
                        if asusd_ok {
                            Ok(())
                        } else {
                            match ctx.sysfs.kbd_brightness_write_pair(lvl) {
                                Ok(pair) => write_via_helper_async(&[pair], None, true).await,
                                Err(e) => Err(e),
                            }
                        }
                    }
                    Err(e) => Err(e),
                }
            };
            if res.is_ok() {
                let _ = update_hardware_state(&st_dir, |st| {
                    st.kbd_brightness = Some(lvl);
                });
            }
            notify_res(
                ev_tx,
                res.map(|()| format!("Keyboard brightness set to {lvl}"))
                    .map_err(|e| e.to_string()),
            )
            .await;
        }
        GuiCommand::SetKbdEffect(fx) => {
            let st_dir = ctx.effective_state_dir();
            let res = if ctx.is_simulated() {
                if let Some(d) = ctx.dbus_transport().await {
                    d.set_kbd_effect(&fx).await.map_err(|e| e.to_string())
                } else {
                    ctx.sysfs
                        .set_kbd_effect_sysfs(&fx, true)
                        .map_err(|e| e.to_string())
                }
            } else if ctx.sysfs.is_kbd_rgb_mode_writable() && fx.to_tuf_rgb_mode(true).is_ok() {
                write_kbd_effect_sysfs(ctx, &st_dir, &fx).await
            } else if let Some(d) = ctx.dbus().await {
                if asusd_is_running(d).await {
                    let r = d.set_kbd_effect(&fx).await.map_err(|e| e.to_string());
                    if r.is_ok() {
                        if let Ok(mode_str) = fx.to_tuf_rgb_mode(true) {
                            let _ = update_hardware_state(&st_dir, |st| {
                                st.kbd_rgb_mode = Some(mode_str);
                            });
                        }
                    }
                    r
                } else if ctx.sysfs.has_kbd_rgb_sysfs() {
                    write_kbd_effect_sysfs(ctx, &st_dir, &fx).await
                } else if ctx.sysfs.is_hid_aura_writable() {
                    ctx.sysfs
                        .set_kbd_effect_hid(&fx, true)
                        .map_err(|e| e.to_string())
                } else if ctx.sysfs.has_hid_aura() {
                    Err(
                        "ASUS USB HID Aura device is not writable (install 99-asusius.rules and join group asusius)"
                            .to_string(),
                    )
                } else {
                    Err(
                        "kbd_rgb_mode sysfs not present and optional asusd is not running"
                            .to_string(),
                    )
                }
            } else if ctx.sysfs.has_kbd_rgb_sysfs() {
                write_kbd_effect_sysfs(ctx, &st_dir, &fx).await
            } else if ctx.sysfs.is_hid_aura_writable() {
                ctx.sysfs
                    .set_kbd_effect_hid(&fx, true)
                    .map_err(|e| e.to_string())
            } else if ctx.sysfs.has_hid_aura() {
                Err(
                    "ASUS USB HID Aura device is not writable (install 99-asusius.rules and join group asusius)"
                        .to_string(),
                )
            } else {
                Err("kbd_rgb_mode sysfs not present and optional asusd is not running".to_string())
            };
            notify_res(
                ev_tx,
                res.map(|()| "Keyboard hardware effect applied".to_string()),
            )
            .await;
        }
        GuiCommand::SetKbdPowerStates(states) => {
            let st_dir = ctx.effective_state_dir();
            let res = if ctx.is_simulated() {
                if let Some(d) = ctx.dbus_transport().await {
                    d.set_kbd_power_states(&states)
                        .await
                        .map_err(|e| e.to_string())
                } else {
                    Err("no keyboard power-state backend in simulation".into())
                }
            } else if ctx.sysfs.is_kbd_rgb_state_writable() {
                if let Some(first) = states.first() {
                    write_kbd_state_sysfs(ctx, &st_dir, first).await
                } else {
                    Err("no keyboard power-state entries supplied".into())
                }
            } else if let Some(d) = ctx.dbus().await {
                if asusd_is_running(d).await {
                    let r = d
                        .set_kbd_power_states(&states)
                        .await
                        .map_err(|e| e.to_string());
                    if r.is_ok() {
                        if let Some(first) = states.first() {
                            let raw = first.to_tuf_rgb_state(true);
                            let _ = update_hardware_state(&st_dir, |st| {
                                st.kbd_rgb_state = Some(raw);
                            });
                        }
                    }
                    r
                } else if ctx.sysfs.has_kbd_rgb_state_sysfs() {
                    if let Some(first) = states.first() {
                        write_kbd_state_sysfs(ctx, &st_dir, first).await
                    } else {
                        Err("no keyboard power-state entries supplied".into())
                    }
                } else if ctx.sysfs.is_hid_aura_writable() {
                    ctx.sysfs
                        .set_kbd_power_states_hid(&states)
                        .map_err(|e| e.to_string())
                } else if ctx.sysfs.has_hid_aura() {
                    Err(
                        "ASUS USB HID Aura device is not writable (install 99-asusius.rules and join group asusius)"
                            .to_string(),
                    )
                } else {
                    Err(
                        "kbd_rgb_state sysfs not present and optional asusd is not running"
                            .to_string(),
                    )
                }
            } else if ctx.sysfs.has_kbd_rgb_state_sysfs() {
                if let Some(first) = states.first() {
                    write_kbd_state_sysfs(ctx, &st_dir, first).await
                } else {
                    Err("no keyboard power-state entries supplied".into())
                }
            } else if ctx.sysfs.is_hid_aura_writable() {
                ctx.sysfs
                    .set_kbd_power_states_hid(&states)
                    .map_err(|e| e.to_string())
            } else if ctx.sysfs.has_hid_aura() {
                Err(
                    "ASUS USB HID Aura device is not writable (install 99-asusius.rules and join group asusius)"
                        .to_string(),
                )
            } else {
                Err("kbd_rgb_state sysfs not present and optional asusd is not running".to_string())
            };
            notify_res(
                ev_tx,
                res.map(|()| "Keyboard power-state lighting updated".to_string()),
            )
            .await;
        }
        GuiCommand::FetchKbdState => {
            let Some(_g) = try_enter(&ctx.in_flight_kbd) else {
                return;
            };
            let bri = ctx.sysfs.get_kbd_brightness().unwrap_or((3, 3));
            let (rgb, power_states) = if ctx.is_simulated() {
                let fx = KbdEffect::default();
                let supported_modes = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12];
                let mut builtins = BTreeMap::new();
                for &m in &supported_modes {
                    builtins.insert(
                        m,
                        KbdEffect {
                            mode: m,
                            ..fx.clone()
                        },
                    );
                }
                let rgb = Some(KbdRgbState {
                    mode: fx.mode,
                    mode_data: fx,
                    supported_modes,
                    device_type: 1,
                    brightness: bri.0,
                    supported_brightness: vec![0, 1, 2, 3],
                    builtins,
                });
                let ps = match ctx.dbus_transport().await {
                    Some(d) => d.get_kbd_power_states().await.ok(),
                    None => None,
                };
                (rgb, ps)
            } else {
                let asusd_state = match ctx.dbus().await {
                    Some(d) if asusd_is_running(d).await => (
                        d.get_kbd_rgb().await.ok(),
                        d.get_kbd_power_states().await.ok(),
                    ),
                    _ => (None, None),
                };
                if asusd_state.0.is_some() {
                    asusd_state
                } else if ctx.sysfs.has_kbd_rgb_sysfs() {
                    let saved = load_hardware_state(&ctx.effective_state_dir());
                    let fx = saved
                        .kbd_rgb_mode
                        .as_deref()
                        .and_then(|s| {
                            let toks: Vec<u32> =
                                s.split(' ').filter_map(|t| t.parse::<u32>().ok()).collect();
                            if toks.len() == 6 {
                                Some(KbdEffect {
                                    mode: toks[1],
                                    zone: 0,
                                    colour1: [toks[2] as u8, toks[3] as u8, toks[4] as u8],
                                    colour2: [0, 0, 0],
                                    speed: toks[5],
                                    direction: 0,
                                })
                            } else {
                                None
                            }
                        })
                        .unwrap_or_default();
                    let supported_modes = vec![0, 1, 2, 10];
                    let mut builtins = BTreeMap::new();
                    for &m in &supported_modes {
                        builtins.insert(
                            m,
                            KbdEffect {
                                mode: m,
                                ..fx.clone()
                            },
                        );
                    }
                    let supported_brightness: Vec<u32> = (0..=bri.1).collect();
                    let rgb = Some(KbdRgbState {
                        mode: fx.mode,
                        mode_data: fx,
                        supported_modes,
                        device_type: asusius_core::models::TUF_DEVICE_TYPE,
                        brightness: bri.0,
                        supported_brightness,
                        builtins,
                    });
                    let ps = if asusd_state.1.is_some() {
                        asusd_state.1
                    } else if ctx.sysfs.has_kbd_rgb_state_sysfs() {
                        let parsed = saved
                            .kbd_rgb_state
                            .as_deref()
                            .and_then(|s| {
                                let toks: Vec<u8> =
                                    s.split(' ').filter_map(|t| t.parse::<u8>().ok()).collect();
                                if toks.len() == 5 {
                                    Some(KbdPowerZoneState {
                                        zone: 0,
                                        boot: toks[1] != 0,
                                        awake: toks[2] != 0,
                                        sleep: toks[3] != 0,
                                        shutdown: toks[4] != 0,
                                    })
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(KbdPowerZoneState {
                                zone: 0,
                                boot: true,
                                awake: true,
                                sleep: true,
                                shutdown: true,
                            });
                        Some(vec![parsed])
                    } else {
                        None
                    };
                    (rgb, ps)
                } else if ctx.sysfs.has_hid_aura() {
                    let fx = KbdEffect::default();
                    let supported_modes = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12];
                    let mut builtins = BTreeMap::new();
                    for &m in &supported_modes {
                        builtins.insert(
                            m,
                            KbdEffect {
                                mode: m,
                                ..fx.clone()
                            },
                        );
                    }
                    let supported_brightness: Vec<u32> = (0..=bri.1).collect();
                    let rgb = Some(KbdRgbState {
                        mode: fx.mode,
                        mode_data: fx,
                        supported_modes,
                        device_type: 1,
                        brightness: bri.0,
                        supported_brightness,
                        builtins,
                    });
                    let ps = asusd_state.1.or_else(|| {
                        Some(vec![KbdPowerZoneState {
                            zone: 0,
                            boot: true,
                            awake: true,
                            sleep: true,
                            shutdown: true,
                        }])
                    });
                    (rgb, ps)
                } else {
                    asusd_state
                }
            };
            let cfg = AppConfig::load(Some(&ctx.effective_config_path())).unwrap_or_default();
            let _ = ev_tx
                .send(GuiEvent::KbdStateLoaded {
                    brightness: bri,
                    rgb,
                    power_states,
                    config: Box::new(cfg),
                })
                .await;
        }
        GuiCommand::RefreshProcesses => {}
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
            let log_path = ctx.effective_state_dir().join("daemon.log");
            let mut lines = if let Ok(txt) = std::fs::read_to_string(&log_path) {
                txt.lines()
                    .rev()
                    .take(40)
                    .map(|l| l.to_string())
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            if lines.is_empty() && !ctx.is_simulated() && ctx.sock_path.exists() {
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
        GuiCommand::PatchAppConfig {
            patch,
            reload_daemon,
        } => {
            let path = ctx.effective_config_path();
            match AppConfig::apply_patch(Some(&path), &patch) {
                Ok(_cfg) => {
                    let mut reloaded_ok = false;
                    let msg = if reload_daemon && !ctx.use_fake_world {
                        if ctx.sock_path.exists()
                            && send_ipc_op(&ctx.sock_path, IpcOp::Reload, serde_json::json!({}))
                                .await
                                .is_ok()
                        {
                            reloaded_ok = true;
                            "Saved"
                        } else {
                            "Saved · service hasn't reloaded"
                        }
                    } else {
                        "Saved"
                    };
                    if reloaded_ok {
                        if let ConfigPatch::SetEffects { value, .. } = &patch {
                            let want_running = value
                                .active
                                .as_deref()
                                .is_some_and(|s| !s.is_empty() && s != "off");
                            let mut latest = None;
                            for _ in 0..10 {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                                if let Ok(st) = query_daemon_status(&ctx.sock_path).await {
                                    let done = st.effects.running == want_running;
                                    latest = Some(st);
                                    if done {
                                        break;
                                    }
                                }
                            }
                            if let Some(st) = latest {
                                let _ = ev_tx.send(GuiEvent::DaemonStatus(Box::new(st))).await;
                            }
                        }
                    }
                    let _ = ev_tx.send(GuiEvent::ActionOk(msg.into())).await;
                }
                Err(e) => {
                    let _ = ev_tx.send(GuiEvent::ActionErr(e.to_string())).await;
                }
            }
        }
        GuiCommand::SignalProcess {
            pid,
            starttime,
            force_kill,
        } => {
            let exp_start = if starttime == 0 {
                None
            } else {
                Some(starttime)
            };
            let res = signal_process_safe(
                ctx.sysfs.root(),
                pid,
                exp_start,
                force_kill,
                ctx.use_fake_world || ctx.sysfs.is_fake(),
            );
            notify_res(ev_tx, res).await;
        }
        GuiCommand::InspectProcess {
            pid,
            expected_start,
        } => {
            let root = ctx.sysfs.root().to_path_buf();
            let details =
                tokio::task::spawn_blocking(move || inspect_process(&root, pid, expected_start))
                    .await;
            if let Ok(det) = details {
                let _ = ev_tx
                    .send(GuiEvent::ProcessDetailsLoaded(Box::new(det)))
                    .await;
            }
        }
        GuiCommand::SetProcessPriority {
            pid,
            starttime,
            nice,
        } => {
            let is_fake = ctx.use_fake_world || ctx.sysfs.is_fake();
            let root = ctx.sysfs.root().to_path_buf();
            let res = tokio::task::spawn_blocking(move || {
                set_process_priority_safe(&root, pid, Some(starttime), nice, is_fake)
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            notify_res(ev_tx, res).await;
        }
        GuiCommand::FetchServices(scope) => {
            let Some(_g) = try_enter(&ctx.in_flight_services) else {
                return;
            };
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
            asusius_sys::mem::trim_heap();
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
        GuiCommand::FetchServiceLogs { unit, lines } => {
            let res = if ctx.use_fake_world {
                ctx.services_fake.logs(&unit, lines).await
            } else {
                ctx.services_real.logs(&unit, lines).await
            };
            let _ = ev_tx
                .send(GuiEvent::ServiceLogsLoaded {
                    name: unit.name,
                    scope: unit.scope,
                    result: res.map_err(|e| e.to_string()),
                })
                .await;
        }
        GuiCommand::FetchDgpuCulprits => {
            let Some(_g) = try_enter(&ctx.in_flight_culprits) else {
                return;
            };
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
            } else {
                let fallback_scan = || {
                    let sysfs_c = ctx.sysfs.clone();
                    let prov = IpcNvmlProvider::new(
                        ctx.sock_path.clone(),
                        !ctx.use_fake_world && !ctx.sysfs.is_fake(),
                    );
                    async move {
                        tokio::task::spawn_blocking(move || {
                            detect_dgpu_culprits_with(&sysfs_c, &prov)
                        })
                        .await
                        .unwrap_or_else(|_| DgpuCulpritReport {
                            present: false,
                            pci_addr: None,
                            runtime_status: None,
                            power_state: None,
                            dgpu_active: false,
                            on_ac: None,
                            power_w: None,
                            culprits: Vec::new(),
                            note: "dGPU culprit scan failed".into(),
                        })
                    }
                };
                if ctx.sock_path.exists() {
                    match send_ipc_op(&ctx.sock_path, IpcOp::GetCulprits, serde_json::json!({}))
                        .await
                    {
                        Ok(val) => match serde_json::from_value::<DgpuCulpritReport>(val) {
                            Ok(r) => r,
                            Err(_) => fallback_scan().await,
                        },
                        Err(_) => fallback_scan().await,
                    }
                } else {
                    fallback_scan().await
                }
            };
            let _ = ev_tx
                .send(GuiEvent::DgpuCulpritsLoaded(Box::new(rep)))
                .await;
            asusius_sys::mem::trim_heap();
        }
        GuiCommand::StartDiskScan(root) => {
            ctx.disk_scan_cancel.store(false, Ordering::SeqCst);
            let cancel = Arc::clone(&ctx.disk_scan_cancel);
            let tx = ev_tx.clone();
            tokio::task::spawn_blocking(move || {
                let res = scan_disk(&root, Some(cancel.as_ref())).map_err(|e| e.to_string());
                asusius_sys::mem::trim_heap();
                let _ = tx.send_blocking(GuiEvent::DiskScanDone(res));
            });
        }
        GuiCommand::CancelDiskScan => {
            ctx.disk_scan_cancel.store(true, Ordering::SeqCst);
        }
        GuiCommand::FetchDisplayState => {
            let Some(_g) = try_enter(&ctx.in_flight_display) else {
                return;
            };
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
        GuiCommand::FetchPanelOverdrive => {
            let res = if let Some(d) = ctx.dbus_transport().await {
                match d.get_platform_attr("panel_overdrive").await {
                    Ok(v) => Ok(v != 0),
                    Err(_) => ctx
                        .sysfs
                        .get_attributes()
                        .ok()
                        .and_then(|attrs| {
                            attrs
                                .into_iter()
                                .find(|a| a.name == "panel_overdrive")
                                .and_then(|a| a.current)
                        })
                        .map(|v| v != 0)
                        .ok_or_else(|| "panel_overdrive attribute unavailable".to_string()),
                }
            } else {
                ctx.sysfs
                    .get_attributes()
                    .ok()
                    .and_then(|attrs| {
                        attrs
                            .into_iter()
                            .find(|a| a.name == "panel_overdrive")
                            .and_then(|a| a.current)
                    })
                    .map(|v| v != 0)
                    .ok_or_else(|| "panel_overdrive attribute unavailable".to_string())
            };
            let _ = ev_tx.send(GuiEvent::PanelOverdriveLoaded(res)).await;
        }
        GuiCommand::SetPanelOverdrive(on) => {
            let want = if on { 1 } else { 0 };
            let res = if ctx.is_simulated() {
                let sys_res = ctx.sysfs.set_attribute("panel_overdrive", want);
                if let Some(d) = ctx.dbus_transport().await {
                    let _ = d.set_platform_attr("panel_overdrive", want).await;
                }
                sys_res.map_err(|e| e.to_string()).or(Ok(()))
            } else {
                write_armoury_attr(ctx, "panel_overdrive", want).await
            };
            let _ = ev_tx
                .send(GuiEvent::PanelOverdriveLoaded(res.clone().map(|()| on)))
                .await;
            notify_res(
                ev_tx,
                res.map(|()| {
                    format!(
                        "Panel overdrive {}",
                        if on { "enabled" } else { "disabled" }
                    )
                }),
            )
            .await;
        }
        GuiCommand::FetchUPowerHistory(range) => {
            Box::pin(handle_upower_history(ctx, ev_tx, range, None, 0)).await;
        }
        GuiCommand::FetchUPowerDeviceHistory {
            range,
            device_path,
            generation,
        } => {
            Box::pin(handle_upower_history(
                ctx,
                ev_tx,
                range,
                device_path,
                generation,
            ))
            .await;
        }
        GuiCommand::FetchBatteryAnalytics => {
            let health = ctx.sysfs.read_battery_health_summary();
            let store = asusius_core::analytics::AnalyticsStore::new(
                ctx.effective_state_dir().join("power_analytics.jsonl"),
            );
            let rows = store.read_since(None, 2000).unwrap_or_default();
            let summary = summarize_samples(
                &rows,
                health.current_energy_wh_if_wh(),
                health.full_energy_wh_if_wh(),
            );
            let _ = ev_tx
                .send(GuiEvent::BatteryAnalyticsLoaded {
                    health: Box::new(health),
                    summary: Box::new(summary),
                })
                .await;
        }
        GuiCommand::FetchGpuStatus => {
            let Some(_g) = try_enter(&ctx.in_flight_gpu_status) else {
                return;
            };
            let res = fetch_gpu_status_with_fallback(ctx).await;
            let _ = ev_tx.send(GuiEvent::GpuStatusLoaded(res)).await;
        }
        GuiCommand::SetGpuMode(mode) => {
            let res = if ctx.use_fake_world {
                if let Ok(mut g) = ctx.fake_gpu_status.lock() {
                    let prev = g.mode;
                    g.mode = mode;
                    if g.backend == GpuBackend::Cardwire || prev == mode {
                        g.pending_mode = None;
                        g.pending_action = None;
                    } else {
                        g.pending_mode = Some(mode);
                        g.pending_action = Some(asusius_core::models::GpuAction::Reboot);
                    }
                }
                Ok(format!("GPU mode set to {} (fake world)", mode.as_str()))
            } else {
                let cw_res = match ctx.dbus().await {
                    Some(d) => Some(d.set_gpu_mode(mode).await),
                    None => None,
                };
                match cw_res {
                    Some(Ok(act)) => {
                        if let Ok(mut pm) = ctx.sysfs_pending_gpu_mode.lock() {
                            *pm = None;
                        }
                        Ok(format!("GPU mode set to {} ({act:?})", mode.as_str()))
                    }
                    Some(Err(asusius_core::AsusiusError::BackendUnavailable(_))) | None => {
                        let sysfs_res = match ctx.sysfs.set_gpu_mode(mode) {
                            Ok(act) => Ok(act),
                            Err(asusius_core::AsusiusError::PrivilegeRequired(_))
                                if !ctx.is_simulated() =>
                            {
                                match ctx.sysfs.gpu_mode_write_pairs(mode) {
                                    Ok(pairs) if pairs.is_empty() => {
                                        Ok(asusius_core::models::GpuAction::Nothing)
                                    }
                                    Ok(pairs) => write_via_helper_async(&pairs, None, true)
                                        .await
                                        .map(|()| asusius_core::models::GpuAction::Reboot),
                                    Err(e) => Err(e),
                                }
                            }
                            Err(e) => Err(e),
                        };
                        match sysfs_res {
                            Ok(act) => {
                                if let Ok(mut pm) = ctx.sysfs_pending_gpu_mode.lock() {
                                    *pm = if act == asusius_core::models::GpuAction::Reboot {
                                        Some(mode)
                                    } else {
                                        None
                                    };
                                }
                                Ok(format!(
                                    "GPU mode set to {} via direct /sys ({act:?})",
                                    mode.as_str()
                                ))
                            }
                            Err(e) => Err(e.to_string()),
                        }
                    }
                    Some(Err(e)) => Err(e.to_string()),
                }
            };
            notify_res(ev_tx, res).await;
            let refreshed = fetch_gpu_status_with_fallback(ctx).await;
            if refreshed.is_ok() {
                let _ = ev_tx.send(GuiEvent::GpuStatusLoaded(refreshed)).await;
            }
        }
        GuiCommand::FetchFanCurves {
            profile,
            request_id,
        } => {
            if let Ok(mut pending) = ctx.latest_fans_fetch.lock() {
                *pending = Some((profile, request_id));
            }
            let Some(_g) = try_enter(&ctx.in_flight_fans) else {
                return;
            };
            loop {
                let next = ctx.latest_fans_fetch.lock().ok().and_then(|mut g| g.take());
                let Some((prof, req_id)) = next else {
                    break;
                };
                let res = if ctx.is_simulated() {
                    if let Some(d) = ctx.dbus_transport().await {
                        d.get_fan_curves(prof).await.map_err(|e| e.to_string())
                    } else {
                        ctx.sysfs.get_fan_curves().map_err(|e| e.to_string())
                    }
                } else {
                    let active_matches = ctx.sysfs.get_profile().ok().is_none_or(|cur| cur == prof);
                    let sys_res = if active_matches {
                        ctx.sysfs.get_fan_curves().map_err(|e| e.to_string())
                    } else {
                        Err(
                            "Only the active profile's curve is readable via direct sysfs."
                                .to_string(),
                        )
                    };
                    if let Some(d) = ctx.dbus().await {
                        if asusd_is_running(d).await {
                            match d.get_fan_curves(prof).await {
                                Ok(v) => Ok(v),
                                Err(_) => sys_res,
                            }
                        } else {
                            sys_res
                        }
                    } else {
                        sys_res
                    }
                };
                let _ = ev_tx
                    .send(GuiEvent::FanCurvesLoaded {
                        profile: prof,
                        request_id: req_id,
                        curves: res,
                    })
                    .await;
            }
        }
        GuiCommand::SetFanCurve {
            profile,
            fan_key,
            revision,
            curve,
        } => {
            let st_dir = ctx.effective_state_dir();
            let apply_res: Result<FanCurve, String> = if ctx.is_simulated() {
                if let Some(d) = ctx.dbus_transport().await {
                    match d.set_fan_curve(profile, &curve).await {
                        Ok(()) => d
                            .get_fan_curves(profile)
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|curves| {
                                curves
                                    .into_iter()
                                    .find(|c| {
                                        c.fan.trim().eq_ignore_ascii_case(&fan_key)
                                            || c.fan.trim().eq_ignore_ascii_case(curve.fan.trim())
                                    })
                                    .ok_or_else(|| {
                                        format!(
                                            "{} fan curve missing from backend readback after write",
                                            curve.fan
                                        )
                                    })
                            }),
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    ctx.sysfs
                        .set_fan_curve(&curve)
                        .and_then(|()| ctx.sysfs.get_fan_curves())
                        .map_err(|e| e.to_string())
                        .and_then(|curves| {
                            curves
                                .into_iter()
                                .find(|c| {
                                    c.fan.trim().eq_ignore_ascii_case(&fan_key)
                                        || c.fan.trim().eq_ignore_ascii_case(curve.fan.trim())
                                })
                                .ok_or_else(|| {
                                    format!(
                                        "{} fan curve missing from sysfs readback after write",
                                        curve.fan
                                    )
                                })
                        })
                }
            } else {
                let use_asusd = if let Some(d) = ctx.dbus().await {
                    asusd_is_running(d).await
                } else {
                    false
                };
                if use_asusd {
                    if let Some(d) = ctx.dbus().await {
                        match d.set_fan_curve(profile, &curve).await {
                            Ok(()) => match d.get_fan_curves(profile).await {
                                Ok(curves) => curves
                                    .into_iter()
                                    .find(|c| {
                                        c.fan.trim().eq_ignore_ascii_case(&fan_key)
                                            || c.fan.trim().eq_ignore_ascii_case(curve.fan.trim())
                                    })
                                    .ok_or_else(|| {
                                        format!(
                                            "{} fan curve missing from backend readback after write",
                                            curve.fan
                                        )
                                    }),
                                Err(e) => Err(format!(
                                    "Applied {} fan curve but readback failed: {e}",
                                    curve.fan
                                )),
                            },
                            Err(e) => Err(e.to_string()),
                        }
                    } else {
                        Err("optional asusd disconnected".into())
                    }
                } else if ctx
                    .sysfs
                    .get_profile()
                    .ok()
                    .is_some_and(|cur| cur != profile)
                {
                    Err(
                        "Only the active profile's curve is editable via direct sysfs. Switch to this profile first."
                            .to_string(),
                    )
                } else {
                    let write_res = match ctx.sysfs.set_fan_curve(&curve) {
                        Ok(()) => Ok(()),
                        Err(asusius_core::AsusiusError::PrivilegeRequired(_)) => {
                            match ctx.sysfs.fan_curve_write_pairs(&curve) {
                                Ok(pairs) => write_via_helper_async(&pairs, None, true)
                                    .await
                                    .map_err(|e| e.to_string()),
                                Err(e) => Err(e.to_string()),
                            }
                        }
                        Err(e) => Err(e.to_string()),
                    };
                    match write_res {
                        Ok(()) => ctx
                            .sysfs
                            .get_fan_curves()
                            .map_err(|e| {
                                format!("Applied {} fan curve but readback failed: {e}", curve.fan)
                            })
                            .and_then(|curves| {
                                curves
                                    .into_iter()
                                    .find(|c| {
                                        c.fan.trim().eq_ignore_ascii_case(&fan_key)
                                            || c.fan.trim().eq_ignore_ascii_case(curve.fan.trim())
                                    })
                                    .ok_or_else(|| {
                                        format!(
                                            "{} fan curve missing from sysfs readback after write",
                                            curve.fan
                                        )
                                    })
                            }),
                        Err(e) => Err(e),
                    }
                }
            };
            if let Ok(ref verified) = apply_res {
                let _ = update_hardware_state(&st_dir, |st| {
                    st.upsert_fan_curve(profile, verified.clone());
                });
            }
            let _ = ev_tx
                .send(GuiEvent::FanCurveApplied {
                    profile,
                    fan_key,
                    revision,
                    result: apply_res.clone(),
                })
                .await;
            let toast_res = apply_res.map(|verified| {
                format!(
                    "Verified {} fan curve for {}",
                    verified.fan,
                    profile.cli_name()
                )
            });
            notify_res(ev_tx, toast_res).await;
        }
        GuiCommand::ResetFanCurves(profile) => {
            let st_dir = ctx.effective_state_dir();
            let use_asusd = if ctx.is_simulated() {
                false
            } else if let Some(d) = ctx.dbus().await {
                asusd_is_running(d).await
            } else {
                false
            };
            let res = if ctx.is_simulated() {
                if let Some(d) = ctx.dbus_transport().await {
                    d.reset_fan_curves(profile)
                        .await
                        .map(|()| format!("Reset fan curves for {}", profile.cli_name()))
                        .map_err(|e| e.to_string())
                } else {
                    ctx.sysfs
                        .reset_fan_curves()
                        .map(|()| format!("Reset fan curves for {}", profile.cli_name()))
                        .map_err(|e| e.to_string())
                }
            } else if use_asusd {
                if let Some(d) = ctx.dbus().await {
                    d.reset_fan_curves(profile)
                        .await
                        .map(|()| format!("Reset fan curves for {}", profile.cli_name()))
                        .map_err(|e| e.to_string())
                } else {
                    Err("optional asusd disconnected".into())
                }
            } else if ctx
                .sysfs
                .get_profile()
                .ok()
                .is_some_and(|cur| cur != profile)
            {
                Err(
                    "Only the active profile's curve can be reset via direct sysfs. Switch to this profile first."
                        .to_string(),
                )
            } else {
                match ctx.sysfs.reset_fan_curves() {
                    Ok(()) => Ok(format!("Reset fan curves for {}", profile.cli_name())),
                    Err(asusius_core::AsusiusError::PrivilegeRequired(_)) => {
                        match ctx.sysfs.reset_fan_curves_write_pairs() {
                            Ok(pairs) => write_via_helper_async(&pairs, None, true)
                                .await
                                .map(|()| format!("Reset fan curves for {}", profile.cli_name()))
                                .map_err(|e| e.to_string()),
                            Err(e) => Err(e.to_string()),
                        }
                    }
                    Err(e) => Err(e.to_string()),
                }
            };
            let ok = res.is_ok();
            if ok {
                let _ = update_hardware_state(&st_dir, |st| {
                    st.fan_curves.remove(profile.as_str());
                });
            }
            notify_res(ev_tx, res).await;
            if ok {
                let refreshed = if ctx.is_simulated() || use_asusd {
                    if let Some(d) = ctx.dbus_transport().await {
                        d.get_fan_curves(profile).await.map_err(|e| e.to_string())
                    } else {
                        ctx.sysfs.get_fan_curves().map_err(|e| e.to_string())
                    }
                } else {
                    ctx.sysfs.get_fan_curves().map_err(|e| e.to_string())
                };
                let _ = ev_tx
                    .send(GuiEvent::FanCurvesLoaded {
                        profile,
                        request_id: 0,
                        curves: refreshed,
                    })
                    .await;
            }
        }
        GuiCommand::FetchPowerAndFirmware => {
            let Some(_g) = try_enter(&ctx.in_flight_power_fw) else {
                return;
            };
            let ppd = if let Some(d) = ctx.dbus_transport().await {
                d.get_ppd_status().await.ok()
            } else {
                None
            };
            let asusd_coexistence = if !ctx.is_simulated() {
                let active = match ctx.dbus().await {
                    Some(d) => asusd_is_running(d).await,
                    None => false,
                };
                active
                    .then(|| asusius_sys::sysfs::read_asusd_coexistence_warning(ctx.sysfs.root()))
                    .flatten()
            } else {
                None
            };
            let (limits, attrs, pending_reboot, cpu_tuning, cfg) = (
                ctx.sysfs.get_limits().unwrap_or_default(),
                ctx.sysfs.get_attributes().unwrap_or_default(),
                ctx.sysfs.armoury_pending_reboot(),
                ctx.sysfs.cpu_tuning_state(),
                AppConfig::load(Some(&ctx.effective_config_path())).unwrap_or_default(),
            );
            let _ = ev_tx
                .send(GuiEvent::PowerAndFirmwareLoaded {
                    limits,
                    attrs,
                    pending_reboot,
                    cpu_tuning,
                    ppd,
                    asusd_coexistence,
                    config: Box::new(cfg),
                })
                .await;
        }
        GuiCommand::SetPowerLimit { name, value } => {
            let res = if ctx.is_simulated() {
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
            let res = if ctx.is_simulated() {
                let r = ctx.sysfs.set_attribute(&name, value);
                if let Some(d) = ctx.dbus_transport().await {
                    let _ = d.set_platform_attr(&name, value).await;
                }
                r.map_err(|e| e.to_string())
                    .or(Ok(()))
                    .map(|()| format!("{name} set to {value}"))
            } else {
                write_armoury_attr(ctx, &name, value)
                    .await
                    .map(|()| format!("{name} set to {value}"))
            };
            let ok = res.is_ok();
            notify_res(ev_tx, res).await;
            if ok {
                let ppd = if let Some(d) = ctx.dbus_transport().await {
                    d.get_ppd_status().await.ok()
                } else {
                    None
                };
                let asusd_coexistence = if !ctx.is_simulated() {
                    let active = match ctx.dbus().await {
                        Some(d) => asusd_is_running(d).await,
                        None => false,
                    };
                    active
                        .then(|| {
                            asusius_sys::sysfs::read_asusd_coexistence_warning(ctx.sysfs.root())
                        })
                        .flatten()
                } else {
                    None
                };
                let (limits, attrs, pending_reboot, cpu_tuning, cfg) = (
                    ctx.sysfs.get_limits().unwrap_or_default(),
                    ctx.sysfs.get_attributes().unwrap_or_default(),
                    ctx.sysfs.armoury_pending_reboot(),
                    ctx.sysfs.cpu_tuning_state(),
                    AppConfig::load(Some(&ctx.effective_config_path())).unwrap_or_default(),
                );
                let _ = ev_tx
                    .send(GuiEvent::PowerAndFirmwareLoaded {
                        limits,
                        attrs,
                        pending_reboot,
                        cpu_tuning,
                        ppd,
                        asusd_coexistence,
                        config: Box::new(cfg),
                    })
                    .await;
            }
        }
        GuiCommand::SetCpuTurboBoost(enable) => {
            let res = match ctx.sysfs.set_turbo_boost(enable) {
                Ok(()) => Ok(format!(
                    "CPU turbo boost {}",
                    if enable { "enabled" } else { "disabled" }
                )),
                Err(asusius_core::AsusiusError::PrivilegeRequired(_)) if !ctx.is_simulated() => {
                    match ctx.sysfs.turbo_boost_sysfs_pair(enable) {
                        Ok(pair) => write_via_helper_async(&[pair], None, true)
                            .await
                            .map(|()| {
                                format!(
                                    "CPU turbo boost {}",
                                    if enable { "enabled" } else { "disabled" }
                                )
                            })
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(e) => Err(e.to_string()),
            };
            notify_res(ev_tx, res).await;
            let ppd = if let Some(d) = ctx.dbus_transport().await {
                d.get_ppd_status().await.ok()
            } else {
                None
            };
            let asusd_coexistence = if !ctx.is_simulated() {
                let active = match ctx.dbus().await {
                    Some(d) => asusd_is_running(d).await,
                    None => false,
                };
                active
                    .then(|| asusius_sys::sysfs::read_asusd_coexistence_warning(ctx.sysfs.root()))
                    .flatten()
            } else {
                None
            };
            let (limits, attrs, pending_reboot, cpu_tuning, cfg) = (
                ctx.sysfs.get_limits().unwrap_or_default(),
                ctx.sysfs.get_attributes().unwrap_or_default(),
                ctx.sysfs.armoury_pending_reboot(),
                ctx.sysfs.cpu_tuning_state(),
                AppConfig::load(Some(&ctx.effective_config_path())).unwrap_or_default(),
            );
            let _ = ev_tx
                .send(GuiEvent::PowerAndFirmwareLoaded {
                    limits,
                    attrs,
                    pending_reboot,
                    cpu_tuning,
                    ppd,
                    asusd_coexistence,
                    config: Box::new(cfg),
                })
                .await;
        }
        GuiCommand::SetCpuEpp(epp) => {
            let res = match ctx.sysfs.set_cpu_epp(&epp) {
                Ok(()) => Ok(format!("CPU energy preference set to {epp}")),
                Err(asusius_core::AsusiusError::PrivilegeRequired(_)) if !ctx.is_simulated() => {
                    match ctx.sysfs.cpu_epp_sysfs_pairs(&epp) {
                        Ok(pairs) => write_via_helper_async(&pairs, None, true)
                            .await
                            .map(|()| format!("CPU energy preference set to {epp}"))
                            .map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    }
                }
                Err(e) => Err(e.to_string()),
            };
            notify_res(ev_tx, res).await;
            let ppd = if let Some(d) = ctx.dbus_transport().await {
                d.get_ppd_status().await.ok()
            } else {
                None
            };
            let asusd_coexistence = if !ctx.is_simulated() {
                let active = match ctx.dbus().await {
                    Some(d) => asusd_is_running(d).await,
                    None => false,
                };
                active
                    .then(|| asusius_sys::sysfs::read_asusd_coexistence_warning(ctx.sysfs.root()))
                    .flatten()
            } else {
                None
            };
            let (limits, attrs, pending_reboot, cpu_tuning, cfg) = (
                ctx.sysfs.get_limits().unwrap_or_default(),
                ctx.sysfs.get_attributes().unwrap_or_default(),
                ctx.sysfs.armoury_pending_reboot(),
                ctx.sysfs.cpu_tuning_state(),
                AppConfig::load(Some(&ctx.effective_config_path())).unwrap_or_default(),
            );
            let _ = ev_tx
                .send(GuiEvent::PowerAndFirmwareLoaded {
                    limits,
                    attrs,
                    pending_reboot,
                    cpu_tuning,
                    ppd,
                    asusd_coexistence,
                    config: Box::new(cfg),
                })
                .await;
        }
        GuiCommand::ApplyScenario(id) => {
            if !ctx.is_simulated() && ctx.sock_path.exists() {
                let res = send_ipc_op(
                    &ctx.sock_path,
                    IpcOp::ApplyScenario,
                    serde_json::json!({ "id": id }),
                )
                .await;
                let msg = res.map(|v| {
                    v.get("summary")
                        .and_then(|s| s.as_str())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("Applied scenario {id}"))
                });
                notify_res(ev_tx, msg).await;
            } else {
                let cfg = AppConfig::load(Some(&ctx.effective_config_path())).unwrap_or_default();
                if let Some(sc) = cfg.all_scenarios().into_iter().find(|s| s.id == id) {
                    let caps = asusius_core::ScenarioCapabilities {
                        profile: true,
                        cpu_epp: sc.cpu_epp.is_some(),
                        turbo_boost: sc.turbo_boost.is_some(),
                        kbd_brightness: sc.kbd_brightness.is_some(),
                        charge_limit: sc.charge_limit.is_some(),
                        service_running: false,
                        ..Default::default()
                    };
                    let mut plan = asusius_core::build_scenario_plan(&sc, &caps);
                    plan.profile_only_fallback = false;
                    let prof_res = if !ctx.is_simulated() {
                        if let Some(d) = ctx.dbus().await {
                            if d.set_profile(sc.profile).await.is_ok() {
                                Ok(())
                            } else {
                                ctx.sysfs.set_profile(sc.profile)
                            }
                        } else {
                            ctx.sysfs.set_profile(sc.profile)
                        }
                    } else {
                        ctx.sysfs.set_profile(sc.profile)
                    };
                    if let Err(e) = &prof_res {
                        plan.set_field_status(
                            "profile",
                            asusius_core::ScenarioFieldStatus::Failed,
                            Some(e.to_string()),
                        );
                    } else {
                        plan.set_field_status(
                            "profile",
                            asusius_core::ScenarioFieldStatus::Applied,
                            None,
                        );
                    }
                    if let Some(epp) = &sc.cpu_epp {
                        match ctx.sysfs.set_cpu_epp(epp) {
                            Ok(()) => plan.set_field_status(
                                "cpu_epp",
                                asusius_core::ScenarioFieldStatus::Applied,
                                None,
                            ),
                            Err(e) => plan.set_field_status(
                                "cpu_epp",
                                asusius_core::ScenarioFieldStatus::Failed,
                                Some(e.to_string()),
                            ),
                        }
                    }
                    if let Some(tb) = sc.turbo_boost {
                        match ctx.sysfs.set_turbo_boost(tb) {
                            Ok(()) => plan.set_field_status(
                                "turbo_boost",
                                asusius_core::ScenarioFieldStatus::Applied,
                                None,
                            ),
                            Err(e) => plan.set_field_status(
                                "turbo_boost",
                                asusius_core::ScenarioFieldStatus::Failed,
                                Some(e.to_string()),
                            ),
                        }
                    }
                    if let Some(bri) = sc.kbd_brightness {
                        match ctx.sysfs.set_kbd_brightness(bri) {
                            Ok(()) => plan.set_field_status(
                                "kbd_brightness",
                                asusius_core::ScenarioFieldStatus::Applied,
                                None,
                            ),
                            Err(e) => plan.set_field_status(
                                "kbd_brightness",
                                asusius_core::ScenarioFieldStatus::Failed,
                                Some(e.to_string()),
                            ),
                        }
                    }
                    if let Some(lim) = sc.charge_limit {
                        match ctx.sysfs.set_battery_threshold(lim) {
                            Ok(()) => plan.set_field_status(
                                "charge_limit",
                                asusius_core::ScenarioFieldStatus::Applied,
                                None,
                            ),
                            Err(e) => plan.set_field_status(
                                "charge_limit",
                                asusius_core::ScenarioFieldStatus::Failed,
                                Some(e.to_string()),
                            ),
                        }
                    }
                    let res = prof_res
                        .map(|()| plan.summary_line())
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
            let res = if !ctx.is_simulated() && ctx.sock_path.exists() {
                send_ipc_op(
                    &ctx.sock_path,
                    IpcOp::RestoreScenario,
                    serde_json::json!({}),
                )
                .await
                .map(|_| "Restored previous settings".to_string())
            } else {
                ctx.sysfs
                    .set_profile(Profile::Balanced)
                    .map(|()| "Restored Balanced profile".to_string())
                    .map_err(|e| e.to_string())
            };
            notify_res(ev_tx, res).await;
        }
        GuiCommand::AutomationDryRun { rule } => {
            let res = if !ctx.is_simulated() && ctx.sock_path.exists() {
                let params = match rule {
                    Some(r) => serde_json::json!({ "rule": r }),
                    None => serde_json::json!({}),
                };
                send_ipc_op(&ctx.sock_path, IpcOp::AutomationDryRun, params).await
            } else {
                let cfg = AppConfig::load(Some(&ctx.effective_config_path())).unwrap_or_default();
                let parsed =
                    parse_rules_from_values(&cfg.automation.rules).map_err(|e| e.to_string());
                match parsed {
                    Ok(rules) => {
                        let matched: Vec<String> = rules
                            .iter()
                            .filter(|r| r.enabled)
                            .map(|r| r.id.clone())
                            .collect();
                        let actions: Vec<serde_json::Value> = rule
                            .as_ref()
                            .and_then(|v| AutomationRule::from_value(v, 0).ok())
                            .map(|r| {
                                r.actions
                                    .iter()
                                    .map(|a| {
                                        serde_json::json!({
                                            "action": a.describe(),
                                            "ok": true,
                                            "detail": "daemon offline (config validation only)"
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        Ok(serde_json::json!({
                            "matched": matched,
                            "winners": {},
                            "actions": actions,
                        }))
                    }
                    Err(e) => Err(e),
                }
            };
            let _ = ev_tx.send(GuiEvent::AutomationDryRunLoaded(res)).await;
        }
        GuiCommand::CheckExtensionStatus => {
            let (installed, enabled, state, detail) =
                run_extension_status(ctx.use_fake_world).await;
            let _ = ev_tx
                .send(GuiEvent::ExtensionStatusLoaded {
                    installed,
                    enabled,
                    state,
                    detail,
                })
                .await;
        }
        GuiCommand::EnableExtension => {
            let res = run_extension_enable(ctx.use_fake_world).await;
            notify_res(ev_tx, res).await;
            let (installed, enabled, state, detail) =
                run_extension_status(ctx.use_fake_world).await;
            let _ = ev_tx
                .send(GuiEvent::ExtensionStatusLoaded {
                    installed,
                    enabled,
                    state,
                    detail,
                })
                .await;
        }
        GuiCommand::RebootSystem => {
            let res = reboot_system_interactive(ctx.use_fake_world || ctx.sysfs.is_fake()).await;
            notify_res(ev_tx, res).await;
        }
        GuiCommand::CheckUpdates => {
            let Some(_g) = try_enter(&ctx.in_flight_updates) else {
                return;
            };
            let res = if ctx.use_fake_world {
                ctx.updates_fake.check(ctx.sysfs.root()).await
            } else {
                let r = ctx.updates_real.check(ctx.sysfs.root()).await;
                if !ctx.is_simulated() {
                    if let Ok(ref rep) = r {
                        let _ = write_updates_cache(rep);
                    }
                }
                r
            };
            let _ = ev_tx
                .send(GuiEvent::UpdatesChecked(res.map_err(|e| e.to_string())))
                .await;
            asusius_sys::mem::trim_heap();
        }
        GuiCommand::RefreshUpdates {
            refresh_metadata,
            skip_unreachable,
        } => {
            let Some(_g) = try_enter(&ctx.in_flight_updates) else {
                return;
            };
            let res = if ctx.use_fake_world {
                ctx.updates_fake.check(ctx.sysfs.root()).await
            } else {
                let r = ctx
                    .updates_real
                    .check_with_options(ctx.sysfs.root(), refresh_metadata, skip_unreachable)
                    .await;
                if !ctx.is_simulated() {
                    if let Ok(ref rep) = r {
                        let _ = write_updates_cache(rep);
                    }
                }
                r
            };
            let _ = ev_tx
                .send(GuiEvent::UpdatesChecked(res.map_err(|e| e.to_string())))
                .await;
            asusius_sys::mem::trim_heap();
        }
        GuiCommand::CancelUpdates => {
            ctx.updates_cancel.store(true, Ordering::SeqCst);
        }
        GuiCommand::ProbeAptRepos => {
            let res = if ctx.is_simulated() {
                Vec::new()
            } else {
                let origins = discover_apt_origins(ctx.sysfs.root());
                let proxy = ProxyConfig::from_root_and_env(ctx.sysfs.root());
                if origins.is_empty() {
                    Vec::new()
                } else {
                    probe_origins(&origins, &proxy, DEFAULT_PREFLIGHT_TIMEOUT).await
                }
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
            ctx.updates_cancel.store(false, Ordering::SeqCst);
            let _ = ev_tx
                .send(GuiEvent::UpdateProgress(UpdateProgress {
                    source: "all".into(),
                    stage: "applying".into(),
                    fraction: 0.05,
                    line: "Preparing updates…".into(),
                }))
                .await;
            let before_map: BTreeMap<String, String> = report
                .items()
                .into_iter()
                .filter_map(|i| i.current.as_ref().map(|c| (i.id.clone(), c.clone())))
                .collect();
            let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel::<UpdateProgress>();
            let ev_fwd = ev_tx.clone();
            let fwd_task = tokio::spawn(async move {
                while let Some(prog) = prx.recv().await {
                    let _ = ev_fwd.send(GuiEvent::UpdateProgress(prog)).await;
                }
            });
            let res = {
                let ptx = ptx;
                if ctx.use_fake_world || ctx.sysfs.is_fake() {
                    let r = ctx.updates_fake.apply(&report, &selection).await;
                    let _ = ptx.send(UpdateProgress {
                        source: "all".into(),
                        stage: "done".into(),
                        fraction: 1.0,
                        line: "Simulated updates complete".into(),
                    });
                    r
                } else {
                    ctx.updates_real
                        .apply_with_progress(
                            &report,
                            &selection,
                            Some(ctx.updates_cancel.as_ref()),
                            move |prog| {
                                let _ = ptx.send(prog);
                            },
                        )
                        .await
                }
            };
            let _ = fwd_task.await;
            match res {
                Ok(rec) => {
                    let ok_ids: std::collections::BTreeSet<&str> = rec
                        .items
                        .iter()
                        .filter(|i| matches!(i.status.as_str(), "installed" | "restart"))
                        .map(|i| i.id.as_str())
                        .collect();
                    let after_map: BTreeMap<String, String> = rec
                        .items
                        .iter()
                        .filter(|i| ok_ids.contains(i.id.as_str()))
                        .filter_map(|i| i.new_version.as_ref().map(|v| (i.id.clone(), v.clone())))
                        .collect();
                    let diffs = if rec.diffs.is_empty() {
                        diff_package_versions(&before_map, &after_map)
                            .into_iter()
                            .filter(|d| ok_ids.contains(d.id.as_str()))
                            .collect()
                    } else {
                        rec.diffs.clone()
                    };
                    let store = UpdatesHistoryStore::new(ctx.effective_updates_history_path());
                    // `SystemUpdatesRunner::apply_with_progress` already appends non-dry-run records;
                    // only append here for FakeUpdatesRunner so real runs are never double-logged.
                    let is_fake = ctx.use_fake_world || ctx.sysfs.is_fake();
                    if ctx.use_fake_world || ctx.sysfs.is_fake() {
                        let _ = store.append(&rec);
                    }
                    let all_ok = rec
                        .items
                        .iter()
                        .all(|i| i.error.is_none() && i.status != "error" && i.status != "failed");
                    let mut failed_repos = Vec::new();
                    let mut seen_hosts = std::collections::BTreeSet::new();
                    let mut error_detail: Option<String> = None;
                    if !all_ok {
                        for it in &rec.items {
                            if let Some(ref err) = it.error {
                                let trimmed = err.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if error_detail.is_none() {
                                    error_detail = Some(trimmed.to_string());
                                }
                                for host in extract_failed_apt_hosts(trimmed) {
                                    if seen_hosts.insert(host.clone()) {
                                        failed_repos.push(host);
                                    }
                                }
                            }
                        }
                    }
                    let summary = if all_ok {
                        format!("Updated {} item(s)", rec.items.len())
                    } else if !failed_repos.is_empty() {
                        format!("Update failed: {} unreachable", failed_repos.join(", "))
                    } else {
                        format!("{} item(s) had errors", rec.items.len())
                    };
                    // Refresh/reconcile cached report immediately after every real apply so installed
                    // items never remain stuck as pending alongside "Updated".
                    if !selection.dry_run {
                        let fresh_rep = if is_fake {
                            let pruned = asusius_sys::updates_runner::prune_installed_from_report(
                                &report, &rec,
                            );
                            if let Ok(mut g) = ctx.updates_fake.report.lock() {
                                *g = pruned.clone();
                            }
                            Ok(pruned)
                        } else {
                            match ctx
                                .updates_real
                                .check_with_options(ctx.sysfs.root(), false, false)
                                .await
                            {
                                Ok(rep) => {
                                    let _ = write_updates_cache(&rep);
                                    Ok(rep)
                                }
                                Err(_) => {
                                    let pruned =
                                        asusius_sys::updates_runner::prune_installed_from_report(
                                            &report, &rec,
                                        );
                                    let _ = write_updates_cache(&pruned);
                                    Ok(pruned)
                                }
                            }
                        };
                        let _ = ev_tx.send(GuiEvent::UpdatesChecked(fresh_rep)).await;
                    }
                    let _ = ev_tx
                        .send(GuiEvent::UpdatesApplied {
                            diffs,
                            ok: all_ok,
                            summary,
                            error_detail,
                            failed_repos,
                        })
                        .await;
                    let hist = store.read(None, None);
                    let _ = ev_tx.send(GuiEvent::UpdateHistoryLoaded(hist)).await;
                }
                Err(e) => {
                    let e_str = e.to_string();
                    let failed_repos = extract_failed_apt_hosts(&e_str);
                    let summary = if !failed_repos.is_empty() {
                        format!("Update failed: {} unreachable", failed_repos.join(", "))
                    } else {
                        e_str.clone()
                    };
                    if !selection.dry_run && !(ctx.use_fake_world || ctx.sysfs.is_fake()) {
                        if let Ok(rep) = ctx
                            .updates_real
                            .check_with_options(ctx.sysfs.root(), false, false)
                            .await
                        {
                            let _ = write_updates_cache(&rep);
                            let _ = ev_tx.send(GuiEvent::UpdatesChecked(Ok(rep))).await;
                        }
                    }
                    let _ = ev_tx
                        .send(GuiEvent::UpdatesApplied {
                            diffs: Vec::new(),
                            ok: false,
                            summary,
                            error_detail: Some(e_str),
                            failed_repos,
                        })
                        .await;
                }
            }
        }
        GuiCommand::FetchUpdateHistory => {
            let store = UpdatesHistoryStore::new(ctx.effective_updates_history_path());
            let hist = store.read(None, None);
            let _ = ev_tx.send(GuiEvent::UpdateHistoryLoaded(hist)).await;
        }
        GuiCommand::FetchCapabilities => {
            let Some(_g) = try_enter(&ctx.in_flight_caps) else {
                return;
            };
            let (dmi, caps) = if ctx.use_fake_world {
                let mut fc = BTreeMap::new();
                fc.insert(Capability::Profile, CapStatus::ok());
                fc.insert(Capability::BatteryThreshold, CapStatus::ok());
                fc.insert(Capability::KbdBrightness, CapStatus::ok());
                fc.insert(Capability::KbdRgb, CapStatus::ok());
                fc.insert(Capability::GpuMode, CapStatus::ok());
                fc.insert(Capability::FanCurves, CapStatus::ok());
                fc.insert(Capability::FirmwareAttributes, CapStatus::ok());
                (
                    DmiInfo {
                        sys_vendor: "ASUSTeK COMPUTER INC.".into(),
                        product_name: "ASUS TUF Gaming F16 FX608JHR".into(),
                        board_name: "FX608JHR".into(),
                        bios_version: "306".into(),
                        ..DmiInfo::default()
                    },
                    fc,
                )
            } else {
                let dmi = ctx.sysfs.read_dmi_safe();
                let mut caps = ctx.sysfs.probe();
                if let Some(d) = ctx.dbus_transport().await {
                    if d.get_gpu_status().await.is_ok() {
                        caps.insert(Capability::GpuMode, CapStatus::ok());
                    }
                    if d.get_kbd_rgb().await.is_ok() {
                        caps.insert(Capability::KbdRgb, CapStatus::ok());
                    }
                    if d.get_fan_curves(Profile::Balanced).await.is_ok() {
                        caps.insert(Capability::FanCurves, CapStatus::ok());
                    }
                    if d.get_platform_attr("panel_overdrive").await.is_ok() {
                        caps.insert(Capability::FirmwareAttributes, CapStatus::ok());
                    }
                }
                (dmi, caps)
            };
            let _ = ev_tx.send(GuiEvent::CapabilitiesLoaded { dmi, caps }).await;
        }
        GuiCommand::Shutdown => {}
    }
}

async fn fetch_gpu_status_with_fallback(ctx: &BackendCtx) -> Result<GpuStatus, String> {
    if ctx.use_fake_world {
        return ctx
            .fake_gpu_status
            .lock()
            .map(|g| g.clone())
            .map_err(|_| "lock error".to_string());
    }
    if let Some(d) = ctx.dbus().await {
        if let Ok(st) = d.get_gpu_status().await {
            return Ok(st);
        }
    }
    let mut st = ctx.sysfs.get_gpu_status().map_err(|e| e.to_string())?;
    if let Ok(pm) = ctx.sysfs_pending_gpu_mode.lock() {
        if let Some(pending) = *pm {
            st.pending_mode = Some(pending);
            st.pending_action = Some(asusius_core::models::GpuAction::Reboot);
        }
    }
    Ok(st)
}

async fn handle_upower_history(
    ctx: &BackendCtx,
    ev_tx: &async_channel::Sender<GuiEvent>,
    range: HistoryRange,
    requested_dev: Option<String>,
    generation: u64,
) {
    if let Ok(mut pending) = ctx.latest_upower_fetch.lock() {
        *pending = Some((range, requested_dev, generation));
    }
    let Some(_g) = try_enter(&ctx.in_flight_upower) else {
        return;
    };
    loop {
        let next = ctx
            .latest_upower_fetch
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        let Some((cur_range, cur_dev, cur_gen)) = next else {
            break;
        };
        let dev_res = if ctx.use_fake_world {
            ctx.upower_fake.enumerate_devices().await
        } else {
            ctx.upower_real.enumerate_devices().await
        };
        match dev_res {
            Ok(devices) => {
                if !ctx.is_simulated() {
                    let summary = ctx.sysfs.read_battery_health_summary();
                    if let Some(v) = summary.voltage_v.filter(|&vv| vv > 0.0) {
                        let st_code = match summary.status.as_deref() {
                            Some("Charging") => 1,
                            Some("Discharging") => 2,
                            Some("Full") => 4,
                            _ => 0,
                        };
                        let _ = LocalVoltageStore::default().record(
                            asusius_sys::upower::VoltageSample {
                                ts: now_s(),
                                device: "BAT".into(),
                                voltage_v: v,
                                state: st_code,
                            },
                        );
                    }
                }
                let bat_path = cur_dev.unwrap_or_else(|| {
                    devices
                        .iter()
                        .find(|d| d.power_supply && d.is_rechargeable)
                        .map(|d| d.object_path.clone())
                        .unwrap_or_else(|| "/org/freedesktop/UPower/devices/DisplayDevice".into())
                });
                let hist_res = if ctx.use_fake_world {
                    ctx.upower_fake.get_history(&bat_path, cur_range).await
                } else {
                    ctx.upower_real.get_history(&bat_path, cur_range).await
                };
                let (mut series, err) = match hist_res {
                    Ok(s) => (s, None),
                    Err(e) => (PowerHistorySeries::default(), Some(e.to_string())),
                };
                if series.voltage.is_empty() && !ctx.is_simulated() {
                    let vstore = LocalVoltageStore::default();
                    let now = now_s();
                    let min_ts = now - f64::from(cur_range.timespan_secs());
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
                        device_path: Some(bat_path),
                        series,
                        range: cur_range,
                        generation: cur_gen,
                        err,
                    })
                    .await;
            }
            Err(e) => {
                let _ = ev_tx
                    .send(GuiEvent::UPowerLoaded {
                        devices: Vec::new(),
                        device_path: cur_dev,
                        series: PowerHistorySeries::default(),
                        range: cur_range,
                        generation: cur_gen,
                        err: Some(e.to_string()),
                    })
                    .await;
            }
        }
    }
    asusius_sys::mem::trim_heap();
}

async fn run_extension_status(fake: bool) -> (bool, bool, String, String) {
    if fake {
        return (true, true, "ACTIVE".into(), "Fake world: active".into());
    }
    let out = tokio::process::Command::new("gnome-extensions")
        .args(["info", "asusius-quick@hamza-gouda"])
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => {
            let txt = String::from_utf8_lossy(&o.stdout).to_string();
            let enabled = txt
                .lines()
                .any(|l| l.trim().starts_with("Enabled:") && l.contains("Yes"))
                || txt
                    .lines()
                    .any(|l| l.trim().starts_with("State:") && l.contains("ACTIVE"));
            let state = txt
                .lines()
                .find(|l| l.trim().starts_with("State:"))
                .map(|l| l.trim().trim_start_matches("State:").trim().to_string())
                .unwrap_or_else(|| if enabled { "ACTIVE" } else { "INACTIVE" }.into());
            (true, enabled, state, txt.trim().to_string())
        }
        Ok(o) => {
            if let Some(dir) = find_installed_extension_dir() {
                return (
                    true,
                    false,
                    "INACTIVE".into(),
                    format!("Installed at {}", dir.display()),
                );
            }
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            (false, false, "NOT_INSTALLED".into(), err)
        }
        Err(e) => {
            if let Some(dir) = find_installed_extension_dir() {
                return (
                    true,
                    false,
                    "INACTIVE".into(),
                    format!("Installed at {}", dir.display()),
                );
            }
            (false, false, "UNAVAILABLE".into(), e.to_string())
        }
    }
}

fn find_installed_extension_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let xdg_dirs =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    let mut candidates = Vec::new();
    if let Some(d) = xdg_data_home {
        candidates.push(d);
    }
    if let Some(h) = home {
        candidates.push(h.join(".local").join("share"));
    }
    candidates.extend(std::env::split_paths(&xdg_dirs));
    for base in candidates {
        let dir = base
            .join("gnome-shell")
            .join("extensions")
            .join("asusius-quick@hamza-gouda");
        if dir.join("metadata.json").is_file() {
            return Some(dir);
        }
    }
    None
}

async fn run_extension_enable(fake: bool) -> Result<String, String> {
    if fake {
        return Ok("GNOME extension enabled (fake world)".into());
    }
    let out = tokio::process::Command::new("gnome-extensions")
        .args(["enable", "asusius-quick@hamza-gouda"])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| format!("gnome-extensions failed: {e}"))?;
    if out.status.success() {
        Ok("Asusius Quick Settings extension enabled".into())
    } else {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if msg.is_empty() {
            format!("gnome-extensions enable exited {}", out.status)
        } else {
            msg
        })
    }
}

async fn reboot_system_interactive(fake: bool) -> Result<String, String> {
    if fake {
        return Ok("Reboot simulated (fake mode)".into());
    }
    asusius_sys::dbus::reboot_system_interactive()
        .await
        .map(|()| "System restart initiated".to_string())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    impl GuiBackendHub {
        pub fn new_for_test() -> Self {
            let (cmd_tx, _cmd_rx) = async_channel::bounded::<GuiCommand>(16);
            Self {
                cmd_tx,
                want_processes: Arc::new(AtomicBool::new(false)),
                want_vmstat: Arc::new(AtomicBool::new(false)),
                sample_hz: Arc::new(AtomicU8::new(1)),
                sampling_paused: Arc::new(AtomicBool::new(false)),
                disk_scan_cancel: Arc::new(AtomicBool::new(false)),
                updates_cancel: Arc::new(AtomicBool::new(false)),
                updates_auto_checked: Arc::new(AtomicBool::new(false)),
                mem_history: Arc::new(std::sync::Mutex::new(MemHistory::default())),
                telemetry_store: Arc::new(std::sync::Mutex::new(SharedTelemetryStore::default())),
                join: None,
            }
        }
    }
    use asusius_core::models::FanPoint;

    fn simulated_test_ctx() -> (OwnedSimDir, BackendCtx, Arc<MockDbusTransport>) {
        let sim_dir = OwnedSimDir::create("asusius-rt-test").unwrap();
        let sys_dir = sim_dir.path().join("sys");
        populate_fake_world_root(&sys_dir).unwrap();
        let sysfs = SysfsBackend::with_simulated_root(&sys_dir).unwrap();
        let sys_bus = new_shared_bus();
        let session_bus = new_shared_bus();
        let mock = Arc::new(MockDbusTransport::default());
        let ctx = BackendCtx {
            services_real: SystemdDbusServices::with_shared_buses(
                sysfs.root().to_path_buf(),
                Arc::clone(&sys_bus),
                Arc::clone(&session_bus),
            ),
            services_fake: FakeServicesBackend::default(),
            display_real: MutterDisplayConfig::with_shared_bus(Arc::clone(&session_bus)),
            display_fake: FakeDisplayConfig::default(),
            upower_real: UPowerDbus::with_shared_bus(Arc::clone(&sys_bus)),
            upower_fake: FakeUPower::default(),
            updates_real: SystemUpdatesRunner::default(),
            updates_fake: FakeUpdatesRunner::default(),
            sysfs,
            sys_bus,
            dbus: tokio::sync::OnceCell::new(),
            fake_dbus: Some(Arc::clone(&mock)),
            sock_path: sim_dir.path().join("run/ipc.sock"),
            sim_config_path: Some(sim_dir.path().join("config/config.json")),
            sim_state_dir: Some(sim_dir.path().join("state")),
            use_fake_world: true,
            disk_scan_cancel: Arc::new(AtomicBool::new(false)),
            updates_cancel: Arc::new(AtomicBool::new(false)),
            fake_gpu_status: std::sync::Mutex::new(GpuStatus {
                mode: GpuMode::Hybrid,
                supported: vec![GpuMode::Integrated, GpuMode::Hybrid],
                pending_mode: None,
                pending_action: None,
                dgpu_power: Some("suspended".into()),
                backend: GpuBackend::Cardwire,
            }),
            sysfs_pending_gpu_mode: std::sync::Mutex::new(None),
            in_flight_updates: AtomicBool::new(false),
            in_flight_services: AtomicBool::new(false),
            in_flight_upower: AtomicBool::new(false),
            in_flight_display: AtomicBool::new(false),
            in_flight_caps: AtomicBool::new(false),
            in_flight_culprits: AtomicBool::new(false),
            in_flight_gpu_status: AtomicBool::new(false),
            in_flight_power_fw: AtomicBool::new(false),
            in_flight_kbd: AtomicBool::new(false),
            in_flight_fans: AtomicBool::new(false),
            latest_fans_fetch: std::sync::Mutex::new(None),
            latest_upower_fetch: std::sync::Mutex::new(None),
        };
        (sim_dir, ctx, mock)
    }

    #[tokio::test]
    async fn qa2_simulated_ctx_isolates_all_writes_and_syncs_battery_summary() {
        let (_sim_dir, ctx, mock) = simulated_test_ctx();
        let (ev_tx, ev_rx) = async_channel::unbounded();

        handle_command(GuiCommand::SetProfile(Profile::Quiet), &ctx, &ev_tx).await;
        handle_command(GuiCommand::SetChargeLimit(75), &ctx, &ev_tx).await;
        handle_command(GuiCommand::FetchBatteryAnalytics, &ctx, &ev_tx).await;
        handle_command(GuiCommand::SetKbdBrightness(1), &ctx, &ev_tx).await;
        let curve = FanCurve {
            fan: "cpu".into(),
            points: (0..8)
                .map(|i| FanPoint {
                    temp: 30 + i * 10,
                    pwm: 40 + i * 25,
                })
                .collect(),
            enabled: true,
        };
        handle_command(
            GuiCommand::SetFanCurve {
                profile: Profile::Quiet,
                fan_key: "cpu".into(),
                revision: 1,
                curve: curve.clone(),
            },
            &ctx,
            &ev_tx,
        )
        .await;

        assert_eq!(ctx.sysfs.get_profile().unwrap(), Profile::Quiet);
        assert_eq!(ctx.sysfs.get_battery_threshold().unwrap(), 75);
        assert_eq!(ctx.sysfs.get_kbd_brightness().unwrap().0, 1);
        assert_eq!(mock.get_profile().await.unwrap().0, Profile::Quiet);
        assert_eq!(mock.get_battery_threshold().await.unwrap(), 75);
        assert_eq!(mock.get_kbd_brightness().await.unwrap().0, 1);

        let mut saw_charge_75 = false;
        let mut saw_fan_applied = false;
        while let Ok(ev) = ev_rx.try_recv() {
            match ev {
                GuiEvent::BatteryAnalyticsLoaded { health, .. } => {
                    assert_eq!(health.charge_limit, Some(75));
                    saw_charge_75 = true;
                }
                GuiEvent::FanCurveApplied {
                    profile,
                    fan_key,
                    revision,
                    result,
                } => {
                    assert_eq!(profile, Profile::Quiet);
                    assert_eq!(fan_key, "cpu");
                    assert_eq!(revision, 1);
                    assert_eq!(result.unwrap().points, curve.points);
                    saw_fan_applied = true;
                }
                _ => {}
            }
        }
        assert!(
            saw_charge_75,
            "expected BatteryAnalyticsLoaded with 75% cap"
        );
        assert!(saw_fan_applied, "expected FanCurveApplied from mock dbus");
    }

    #[tokio::test]
    async fn one_shot_full_charge_saves_75_baseline_and_manual_limit_clears_it() {
        let (_sim_dir, ctx, mock) = simulated_test_ctx();
        let (ev_tx, _ev_rx) = async_channel::unbounded();

        handle_command(GuiCommand::SetChargeLimit(75), &ctx, &ev_tx).await;
        assert_eq!(ctx.sysfs.get_battery_threshold().unwrap(), 75);
        assert_eq!(mock.get_battery_threshold().await.unwrap(), 75);

        handle_command(GuiCommand::OneShotFullCharge, &ctx, &ev_tx).await;
        let saved = load_one_shot_charge_state(&ctx.effective_state_dir()).unwrap();
        assert_eq!(saved.restore_limit, 75);
        assert_eq!(ctx.sysfs.get_battery_threshold().unwrap(), 100);

        // Repeated click must preserve 75%, never overwrite it with 100%.
        handle_command(GuiCommand::OneShotFullCharge, &ctx, &ev_tx).await;
        assert_eq!(
            load_one_shot_charge_state(&ctx.effective_state_dir())
                .unwrap()
                .restore_limit,
            75
        );

        // Explicit manual limit overrides and clears pending one-shot restore.
        handle_command(GuiCommand::SetChargeLimit(60), &ctx, &ev_tx).await;
        assert_eq!(load_one_shot_charge_state(&ctx.effective_state_dir()), None);
        assert_eq!(ctx.sysfs.get_battery_threshold().unwrap(), 60);
    }

    #[tokio::test]
    async fn qa2_simulated_apply_updates_closes_progress_channel_and_allows_second_run() {
        let (_sim_dir, ctx, _) = simulated_test_ctx();
        let report = ctx.updates_fake.check(Path::new("/")).await.unwrap();
        let selection = ApplySelection::default();
        let (ev_tx, ev_rx) = async_channel::unbounded();

        for run in 1..=2 {
            tokio::time::timeout(
                Duration::from_secs(2),
                handle_command(
                    GuiCommand::ApplyUpdates {
                        report: report.clone(),
                        selection: selection.clone(),
                    },
                    &ctx,
                    &ev_tx,
                ),
            )
            .await
            .expect("simulated ApplyUpdates must not deadlock on progress channel");

            let mut applied_ok = false;
            while let Ok(ev) = ev_rx.try_recv() {
                if let GuiEvent::UpdatesApplied { ok, .. } = ev {
                    applied_ok = ok;
                }
            }
            assert!(applied_ok, "run {run} should emit UpdatesApplied(ok=true)");
        }
    }

    #[test]
    fn c4_memory_psi_and_swap_rings_retain_full_5_minute_2hz_resolution() {
        let mut store = SharedTelemetryStore::default();
        let mut base = TelemetrySnapshot::default();
        base.mem.total_bytes = 32 * 1024 * 1024 * 1024;
        base.mem.used_bytes = 12 * 1024 * 1024 * 1024;
        base.mem.available_bytes = 20 * 1024 * 1024 * 1024;
        base.mem.psi_some_avg10 = Some(1.25);
        base.mem.psi_full_avg10 = Some(0.10);
        base.mem.swap_in_bps = Some(4096.0);
        base.mem.swap_out_bps = Some(2048.0);
        base.cpu.total_pct = 15.0;

        for step in 0..=600 {
            let t = step as f64 * 0.5;
            store.record(t, &base);
        }

        assert_eq!(store.mem_used_gib.len(), 601);
        assert_eq!(store.mem_psi_some.len(), 601);
        assert_eq!(store.mem_swap_in_bps.len(), 601);
        assert_eq!(
            store.mem_used_gib.to_slices().0.first().copied(),
            Some(0.0),
            "oldest sample across full 300 s at 2 Hz must be retained"
        );
        // Non-memory rings keep their slimmer TELEMETRY_RING_CAP (260 = 2m + jitter headroom at 2 Hz).
        assert_eq!(store.cpu_total.len(), TELEMETRY_RING_CAP);
    }

    #[test]
    fn c4_cadence_transition_1hz_to_2hz_retains_oldest_300s_sample() {
        let mut store = SharedTelemetryStore::default();
        let mut snap = TelemetrySnapshot::default();
        snap.mem.total_bytes = 16 * 1024 * 1024 * 1024;
        snap.mem.used_bytes = 6 * 1024 * 1024 * 1024;
        snap.mem.available_bytes = 10 * 1024 * 1024 * 1024;

        // First 120s at 1 Hz (0..120), next 180s at 2 Hz (120.5..=300.0) = 481 samples total.
        for s in 0..=120 {
            store.record(s as f64, &snap);
        }
        for s in 1..=360 {
            store.record(120.0 + s as f64 * 0.5, &snap);
        }
        let (times, _) = store.mem_used_gib.to_slices();
        assert_eq!(times.len(), 481);
        assert_eq!(times.first().copied(), Some(0.0));
        assert_eq!(times.last().copied(), Some(300.0));
    }

    #[test]
    fn c7_prunes_transient_disk_and_network_interface_rings_beyond_ttl_and_cap() {
        use asusius_sys::sampler::{DiskSample, NetSample};

        let mut store = SharedTelemetryStore::default();
        // Phase 1: churn 1,000 transient veth NICs and transient disks alongside wlan0 + nvme0n1.
        for i in 0..1000usize {
            let t = i as f64 * 0.1;
            let mut snap = TelemetrySnapshot::default();
            snap.disks.push(DiskSample {
                name: "nvme0n1".into(),
                read_bps: 1024.0,
                write_bps: 512.0,
                busy_pct: 5.0,
                ..Default::default()
            });
            snap.disks.push(DiskSample {
                name: format!("sd_{i}"),
                read_bps: 10.0,
                write_bps: 20.0,
                busy_pct: 1.0,
                ..Default::default()
            });
            snap.net.push(NetSample {
                iface: "wlan0".into(),
                rx_bps: 10_000.0,
                tx_bps: 2_000.0,
                is_virtual: false,
                ..Default::default()
            });
            snap.net.push(NetSample {
                iface: format!("veth{i:04}"),
                rx_bps: 100.0,
                tx_bps: 50.0,
                is_virtual: true,
                ..Default::default()
            });
            store.record(t, &snap);
            assert!(
                store.net_rx.len() <= 1 + MAX_INACTIVE_SERIES_ENTRIES + 1,
                "net_rx grew unbounded at step {i}: {}",
                store.net_rx.len()
            );
            assert!(
                store.disk_read.len() <= 1 + MAX_INACTIVE_SERIES_ENTRIES + 1,
                "disk_read grew unbounded at step {i}: {}",
                store.disk_read.len()
            );
        }

        // Note: on the active tick, active transient entry + wlan0 + up to MAX_INACTIVE_SERIES_ENTRIES inactive = <= 18.
        assert!(store.net_rx.contains_key("wlan0"));
        assert!(store.disk_read.contains_key("nvme0n1"));

        // Phase 2: advance past 300s TTL with only persistent interfaces present.
        let mut quiet = TelemetrySnapshot::default();
        quiet.disks.push(DiskSample {
            name: "nvme0n1".into(),
            read_bps: 2048.0,
            write_bps: 1024.0,
            busy_pct: 4.0,
            ..Default::default()
        });
        quiet.net.push(NetSample {
            iface: "wlan0".into(),
            rx_bps: 15_000.0,
            tx_bps: 3_000.0,
            is_virtual: false,
            ..Default::default()
        });
        store.record(450.0, &quiet);

        assert_eq!(store.net_rx.len(), 1);
        assert_eq!(store.net_tx.len(), 1);
        assert!(store.net_rx.contains_key("wlan0"));
        assert_eq!(store.disk_read.len(), 1);
        assert_eq!(store.disk_busy.len(), 1);
        assert!(store.disk_read.contains_key("nvme0n1"));
    }

    #[tokio::test]
    async fn d1_patch_app_config_reports_daemon_reload_status_and_preserves_malformed_file() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        let (_sim_dir, mut ctx, _) = simulated_test_ctx();
        // Force live-path daemon reload behavior (non-simulated branch for IPC reload check).
        ctx.use_fake_world = false;
        let cfg_path = ctx.sim_config_path.clone().unwrap();
        let (ev_tx, ev_rx) = async_channel::unbounded();

        // 1) Offline daemon socket -> Saved · service hasn't reloaded
        handle_command(
            GuiCommand::PatchAppConfig {
                patch: ConfigPatch::SetUpdatesSkipUnreachable {
                    expected: Some(false),
                    value: true,
                },
                reload_daemon: true,
            },
            &ctx,
            &ev_tx,
        )
        .await;
        match ev_rx.recv().await.unwrap() {
            GuiEvent::ActionOk(msg) => assert_eq!(msg, "Saved · service hasn't reloaded"),
            other => panic!("expected ActionOk reload warning, got {other:?}"),
        }

        // 2) Live daemon responding to IpcOp::Reload -> "Saved"
        let sock_path = ctx.sock_path.clone();
        std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&sock_path).unwrap();
        let srv = tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let (r, mut w) = stream.into_split();
                let mut line = String::new();
                let _ = BufReader::new(r).read_line(&mut line).await;
                let req: asusius_core::ipc::IpcRequest = serde_json::from_str(&line).unwrap();
                assert_eq!(req.op, IpcOp::Reload);
                let resp = asusius_core::ipc::IpcResponse::ok(req.id, serde_json::json!({}));
                let _ = w.write_all(resp.to_ndjson().unwrap().as_bytes()).await;
            }
        });
        handle_command(
            GuiCommand::PatchAppConfig {
                patch: ConfigPatch::SetAutomationEnabled {
                    expected: Some(true),
                    value: false,
                },
                reload_daemon: true,
            },
            &ctx,
            &ev_tx,
        )
        .await;
        let _ = srv.await;
        match ev_rx.recv().await.unwrap() {
            GuiEvent::ActionOk(msg) => assert_eq!(msg, "Saved"),
            other => panic!("expected ActionOk Saved, got {other:?}"),
        }
        let saved = AppConfig::load(Some(&cfg_path)).unwrap();
        assert!(saved.updates.skip_unreachable);
        assert!(!saved.automation.enabled);

        // 3) Malformed syntax on disk -> ActionErr & raw file preserved intact
        let corrupt_raw = "{not valid json";
        std::fs::write(&cfg_path, corrupt_raw).unwrap();
        handle_command(
            GuiCommand::PatchAppConfig {
                patch: ConfigPatch::SetUpdatesEnabled {
                    expected: None,
                    value: false,
                },
                reload_daemon: false,
            },
            &ctx,
            &ev_tx,
        )
        .await;
        match ev_rx.recv().await.unwrap() {
            GuiEvent::ActionErr(msg) => assert!(msg.contains("invalid JSON"), "{msg}"),
            other => panic!("expected ActionErr for corrupt config, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), corrupt_raw);
    }

    #[tokio::test]
    async fn standalone_reset_fan_curves_failure_emits_no_loaded_event() {
        let (sim_dir, mut ctx, _) = simulated_test_ctx();
        let pp = sim_dir.path().join("sys/firmware/acpi");
        std::fs::create_dir_all(&pp).unwrap();
        std::fs::write(pp.join("platform_profile"), "balanced\n").unwrap();
        std::fs::write(
            pp.join("platform_profile_choices"),
            "quiet balanced performance\n",
        )
        .unwrap();
        ctx.sysfs = SysfsBackend::with_root(sim_dir.path());
        ctx.use_fake_world = false;
        ctx.fake_dbus = None;

        let (ev_tx, ev_rx) = async_channel::unbounded();
        handle_command(
            GuiCommand::ResetFanCurves(Profile::Performance),
            &ctx,
            &ev_tx,
        )
        .await;

        let first = ev_rx.recv().await.unwrap();
        match first {
            GuiEvent::ActionErr(msg) => assert!(!msg.is_empty(), "expected non-empty error"),
            other => panic!("expected ActionErr, got {other:?}"),
        }
        assert!(
            ev_rx.try_recv().is_err(),
            "failed ResetFanCurves must not emit FanCurvesLoaded"
        );
    }

    #[tokio::test]
    async fn standalone_apply_scenario_applies_extra_knobs() {
        let (sim_dir, mut ctx, _) = simulated_test_ctx();
        let root = sim_dir.path();
        let pp = root.join("sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0");
        std::fs::create_dir_all(&pp).unwrap();
        std::fs::write(pp.join("name"), "asus-wmi\n").unwrap();
        std::fs::write(pp.join("choices"), "quiet balanced performance\n").unwrap();
        std::fs::write(pp.join("profile"), "balanced\n").unwrap();

        let bat = root.join("sys/class/power_supply/BAT0");
        std::fs::create_dir_all(&bat).unwrap();
        std::fs::write(bat.join("type"), "Battery\n").unwrap();
        std::fs::write(bat.join("charge_control_end_threshold"), "100\n").unwrap();

        let led = root.join("sys/class/leds/asus::kbd_backlight");
        std::fs::create_dir_all(&led).unwrap();
        std::fs::write(led.join("brightness"), "3\n").unwrap();
        std::fs::write(led.join("max_brightness"), "3\n").unwrap();

        let epp = root.join("sys/devices/system/cpu/cpufreq/policy0");
        std::fs::create_dir_all(&epp).unwrap();
        std::fs::write(
            epp.join("energy_performance_available_preferences"),
            "default performance balance_performance balance_power power\n",
        )
        .unwrap();
        std::fs::write(
            epp.join("energy_performance_preference"),
            "balance_performance\n",
        )
        .unwrap();

        let pstate = root.join("sys/devices/system/cpu/intel_pstate");
        std::fs::create_dir_all(&pstate).unwrap();
        std::fs::write(pstate.join("no_turbo"), "0\n").unwrap();

        ctx.sysfs = SysfsBackend::with_root(root);
        let cfg_path = ctx.sim_config_path.clone().unwrap();
        let mut cfg = AppConfig::default();
        cfg.scenarios.push(asusius_core::PowerScenario {
            id: "test-quiet-knobs".into(),
            name: "Test Quiet Knobs".into(),
            description: String::new(),
            profile: Profile::Quiet,
            cpu_epp: Some("power".into()),
            turbo_boost: Some(false),
            ppt_limits: std::collections::BTreeMap::new(),
            fan_curve_preset: None,
            kbd_brightness: Some(1),
            charge_limit: Some(80),
            builtin: false,
        });
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

        let (ev_tx, ev_rx) = async_channel::unbounded();
        handle_command(
            GuiCommand::ApplyScenario("test-quiet-knobs".into()),
            &ctx,
            &ev_tx,
        )
        .await;
        match ev_rx.recv().await.unwrap() {
            GuiEvent::ActionOk(msg) => assert!(msg.contains("Quiet profile set."), "{msg}"),
            other => panic!("expected ActionOk, got {other:?}"),
        }
        assert_eq!(ctx.sysfs.get_profile().unwrap(), Profile::Quiet);
        assert_eq!(ctx.sysfs.get_battery_threshold().unwrap(), 80);
        assert_eq!(ctx.sysfs.get_kbd_brightness().unwrap().0, 1);
        assert_eq!(
            std::fs::read_to_string(epp.join("energy_performance_preference"))
                .unwrap()
                .trim(),
            "power"
        );
        assert_eq!(
            std::fs::read_to_string(pstate.join("no_turbo"))
                .unwrap()
                .trim(),
            "1"
        );
    }

    #[test]
    fn telemetry_store_tracks_memory_temp_and_full_per_core_history() {
        use asusius_sys::sampler::CpuCoreTick;

        let mut store = SharedTelemetryStore::default();

        // When only cpu.temp_c is present, temp_mem must stay empty (never mirror CPU package).
        let mut s_cpu_only = TelemetrySnapshot::default();
        s_cpu_only.cpu.temp_c = Some(71.0);
        s_cpu_only.cpu.per_core = vec![CpuCoreTick {
            total_pct: 12.0,
            ..Default::default()
        }];
        store.record(1.0, &s_cpu_only);
        assert!(store.temp_mem.is_empty());
        assert_eq!(store.temp_pkg.latest().map(|(_, v)| v), Some(71.0));

        // Falls back to mem.dimm_temp_c when fans.memory_temp_c is absent.
        let mut s_dimm = TelemetrySnapshot::default();
        s_dimm.cpu.temp_c = Some(72.0);
        s_dimm.mem.dimm_temp_c = Some(44.5);
        s_dimm.cpu.per_core = vec![CpuCoreTick {
            total_pct: 15.0,
            ..Default::default()
        }];
        store.record(2.0, &s_dimm);
        assert_eq!(store.temp_mem.latest().map(|(_, v)| v), Some(44.5));

        // Prefers fans.memory_temp_c when both exist.
        let mut s_fans = TelemetrySnapshot::default();
        s_fans.fans.memory_temp_c = Some(48.0);
        s_fans.mem.dimm_temp_c = Some(45.0);
        s_fans.cpu.per_core = vec![CpuCoreTick {
            total_pct: 20.0,
            ..Default::default()
        }];
        store.record(3.0, &s_fans);
        assert_eq!(store.temp_mem.latest().map(|(_, v)| v), Some(48.0));

        // Per-core ring must hold at least 120 samples (no truncation at legacy 90 cap).
        for i in 4..=140 {
            let mut s = TelemetrySnapshot::default();
            s.cpu.per_core = vec![CpuCoreTick {
                total_pct: (i % 100) as f64,
                ..Default::default()
            }];
            store.record(i as f64, &s);
        }
        assert!(
            store.cores[&0].len() >= 120,
            "expected >= 120 per-core samples, got {}",
            store.cores[&0].len()
        );
    }
}
