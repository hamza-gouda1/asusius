// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::nvml::{NvmlProcessEntry, NvmlProvider, NvmlSession, NvmlSnapshot};
use crate::pci::lookup_pci_device_name;
use crate::procs::ProcEntry;
use crate::sysfs::{read_i64, read_trimmed, SysfsBackend};

pub const MEM_HISTORY_CAP: usize = 610;
pub const APP_MEM_MAX_GROUPS: usize = 128;
pub const APP_MEM_MAX_MEMBERS: usize = 2048;
pub const APP_MEM_MAX_HOPS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheLevelInfo {
    pub level: u32,
    pub kind: String,
    pub size_kb: u64,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CpuPolicyGroup {
    pub policy: String,
    pub cpus: String,
    pub governor: Option<String>,
    pub epp: Option<String>,
    pub min_mhz: Option<u32>,
    pub max_mhz: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct StaticSystemInfo {
    pub cpu_model: String,
    pub cpu_cores_physical: u32,
    pub cpu_cores_logical: u32,
    pub cpu_caches: Vec<CacheLevelInfo>,
    pub mem_total_bytes: u64,
    pub swap_total_bytes: u64,
    pub igpu_name: Option<String>,
    pub igpu_driver: Option<String>,
    pub igpu_pci_addr: Option<String>,
    pub dgpu_name: Option<String>,
    pub dgpu_driver: Option<String>,
    pub dgpu_pci_addr: Option<String>,
    pub dgpu_vram_total_bytes: Option<u64>,
    #[serde(default)]
    pub dgpu_max_gr_mhz: Option<u32>,
    pub hostname: String,
    pub kernel: String,
    pub os_name: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CpuCoreTick {
    pub total_pct: f64,
    pub user_pct: f64,
    pub sys_pct: f64,
    pub iowait_pct: f64,
    pub mhz: Option<f64>,
    #[serde(default)]
    pub core_type: Option<String>,
    #[serde(default)]
    pub core_id: Option<u32>,
    #[serde(default)]
    pub temp_c: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CpuSample {
    pub total_pct: f64,
    pub user_pct: f64,
    pub sys_pct: f64,
    pub iowait_pct: f64,
    pub per_core: Vec<CpuCoreTick>,
    pub avg_mhz: Option<f64>,
    pub governor: Option<String>,
    pub epp: Option<String>,
    pub turbo_enabled: Option<bool>,
    pub package_power_w: Option<f64>,
    pub temp_c: Option<f64>,
    pub load_1: f64,
    pub load_5: f64,
    pub load_15: f64,
    #[serde(default)]
    pub driver: Option<String>,
    #[serde(default)]
    pub pstate_status: Option<String>,
    #[serde(default)]
    pub min_mhz: Option<f64>,
    #[serde(default)]
    pub max_mhz: Option<f64>,
    #[serde(default)]
    pub policy_groups: Vec<CpuPolicyGroup>,
    #[serde(default)]
    pub runnable_threads: Option<u32>,
    #[serde(default)]
    pub total_threads: Option<u32>,
    #[serde(default)]
    pub ctx_switches_s: Option<f64>,
    #[serde(default)]
    pub interrupts_s: Option<f64>,
    #[serde(default)]
    pub rapl_root_only: bool,
    #[serde(default)]
    pub throttle_events: u64,
    #[serde(default)]
    pub core_throttle_events: u64,
    #[serde(default)]
    pub package_throttle_events: u64,
    #[serde(default)]
    pub throttle_time_ms: u64,
    #[serde(default)]
    pub throttle_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ZramDeviceSample {
    pub name: String,
    pub orig_bytes: u64,
    pub compr_bytes: u64,
    pub mem_used_total: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MemSample {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub active_anon_bytes: u64,
    pub active_file_bytes: u64,
    #[serde(default)]
    pub anon_bytes: u64,
    #[serde(default)]
    pub file_bytes: u64,
    #[serde(default)]
    pub shmem_bytes: u64,
    #[serde(default)]
    pub sreclaimable_bytes: u64,
    #[serde(default)]
    pub sunreclaim_bytes: u64,
    #[serde(default)]
    pub dirty_bytes: u64,
    #[serde(default)]
    pub writeback_bytes: u64,
    #[serde(default)]
    pub committed_as_bytes: u64,
    #[serde(default)]
    pub commit_limit_bytes: u64,
    #[serde(default)]
    pub page_tables_bytes: u64,
    #[serde(default)]
    pub kernel_stack_bytes: u64,
    #[serde(default)]
    pub swap_cached_bytes: u64,
    pub buffers_bytes: u64,
    pub cached_bytes: u64,
    pub slab_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_in_pages_s: Option<f64>,
    pub swap_out_pages_s: Option<f64>,
    #[serde(default)]
    pub swap_in_bps: Option<f64>,
    #[serde(default)]
    pub swap_out_bps: Option<f64>,
    pub psi_some_avg10: Option<f64>,
    pub psi_full_avg10: Option<f64>,
    pub zram_orig_bytes: Option<u64>,
    pub zram_compr_bytes: Option<u64>,
    #[serde(default)]
    pub zram_devices: Vec<ZramDeviceSample>,
    pub zswap_stored_bytes: Option<u64>,
    pub zswap_pool_bytes: Option<u64>,
    #[serde(default)]
    pub zswap_meminfo_bytes: Option<u64>,
    #[serde(default)]
    pub zswap_swapped_bytes: Option<u64>,
    #[serde(default)]
    pub dimm_temp_c: Option<f64>,
}

impl MemSample {
    pub fn used_pct(&self) -> f64 {
        if self.total_bytes == 0 {
            0.0
        } else {
            ((self.used_bytes as f64) / (self.total_bytes as f64) * 100.0).clamp(0.0, 100.0)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DgpuSample {
    pub present: bool,
    pub pci_addr: Option<String>,
    pub runtime_status: Option<String>,
    pub power_state: Option<String>,
    #[serde(default)]
    pub state_label: Option<String>,
    pub active: bool,
    pub name: Option<String>,
    pub driver_version: Option<String>,
    pub util_pct: Option<f64>,
    pub mem_util_pct: Option<f64>,
    pub enc_util_pct: Option<f64>,
    pub dec_util_pct: Option<f64>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub gr_mhz: Option<u32>,
    pub mem_mhz: Option<u32>,
    #[serde(default)]
    pub max_gr_mhz: Option<u32>,
    #[serde(default)]
    pub fan_pct: Option<u32>,
    #[serde(default)]
    pub pcie_gen: Option<u32>,
    #[serde(default)]
    pub pcie_width: Option<u32>,
    #[serde(default)]
    pub pcie_max_gen: Option<u32>,
    #[serde(default)]
    pub pcie_max_width: Option<u32>,
    #[serde(default)]
    pub source: Option<String>,
    pub temp_c: Option<f64>,
    pub power_w: Option<f64>,
    pub power_limit_w: Option<f64>,
    pub pstate: Option<u32>,
    pub processes: Vec<NvmlProcessEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrmClientEntry {
    pub pid: u32,
    pub comm: String,
    pub render_ns: u64,
    pub render_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct IgpuSample {
    pub present: bool,
    #[serde(default)]
    pub name: Option<String>,
    pub pci_addr: Option<String>,
    pub driver: Option<String>,
    pub act_mhz: Option<u32>,
    pub req_mhz: Option<u32>,
    pub min_mhz: Option<u32>,
    pub max_mhz: Option<u32>,
    pub render_busy_pct: Option<f64>,
    pub awake_pct: Option<f64>,
    #[serde(default)]
    pub rc6_pct: Option<f64>,
    pub temp_c: Option<f64>,
    #[serde(default)]
    pub engines: BTreeMap<String, f64>,
    #[serde(default)]
    pub throttling: Vec<String>,
    #[serde(default)]
    pub pcie_link: Option<String>,
    #[serde(default)]
    pub client_count: usize,
    pub clients: Vec<DrmClientEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempReading {
    pub label: String,
    pub temp_c: f64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FansSensorsSample {
    pub rpms: BTreeMap<String, u32>,
    pub session_peaks: BTreeMap<String, u32>,
    #[serde(default)]
    pub cpu_fan_rpm: Option<u32>,
    #[serde(default)]
    pub gpu_fan_rpm: Option<u32>,
    #[serde(default)]
    pub mid_fan_rpm: Option<u32>,
    pub cpu_temp_c: Option<f64>,
    pub dgpu_temp_c: Option<f64>,
    pub nvme_temp_c: Option<f64>,
    pub memory_temp_c: Option<f64>,
    pub readings: Vec<TempReading>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DiskSample {
    pub name: String,
    pub model: Option<String>,
    pub read_bps: f64,
    pub write_bps: f64,
    #[serde(default)]
    pub read_iops: f64,
    #[serde(default)]
    pub write_iops: f64,
    #[serde(default)]
    pub await_ms: Option<f64>,
    pub busy_pct: f64,
    pub queue_depth: u64,
    pub temp_c: Option<f64>,
    #[serde(default)]
    pub capacity_bytes: Option<u64>,
    #[serde(default)]
    pub rotational: Option<bool>,
    #[serde(default)]
    pub total_read_bytes: u64,
    #[serde(default)]
    pub total_written_bytes: u64,
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default)]
    pub wwn: Option<String>,
    #[serde(default)]
    pub scheduler: Option<String>,
    #[serde(default)]
    pub firmware_rev: Option<String>,
    #[serde(default)]
    pub nvme_state: Option<String>,
    #[serde(default)]
    pub nvme_transport: Option<String>,
    #[serde(default)]
    pub temp_max_c: Option<f64>,
    #[serde(default)]
    pub temp_crit_c: Option<f64>,
    #[serde(default)]
    pub smart_percentage_used: Option<u8>,
    #[serde(default)]
    pub smart_available_spare: Option<u8>,
    #[serde(default)]
    pub smart_media_errors: Option<u64>,
    #[serde(default)]
    pub smart_power_on_hours: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MountSample {
    pub source: String,
    pub mount_point: String,
    pub fs_type: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub avail_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NetSample {
    pub iface: String,
    pub is_wireless: bool,
    #[serde(default)]
    pub is_virtual: bool,
    #[serde(default)]
    pub kind: String,
    pub link_up: bool,
    pub rx_bps: f64,
    pub tx_bps: f64,
    #[serde(default)]
    pub rx_total_bytes: u64,
    #[serde(default)]
    pub tx_total_bytes: u64,
    #[serde(default)]
    pub speed_mbps: Option<u32>,
    #[serde(default)]
    pub quality_70: Option<u32>,
    pub signal_dbm: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct BatterySample {
    pub present: bool,
    pub on_ac: Option<bool>,
    pub percent: Option<u8>,
    pub status: Option<String>,
    pub power_w: Option<f64>,
    pub voltage_v: Option<f64>,
    pub charge_limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub ts: f64,
    pub uptime_s: f64,
    pub cpu: CpuSample,
    pub mem: MemSample,
    pub dgpu: DgpuSample,
    pub igpu: IgpuSample,
    pub fans: FansSensorsSample,
    pub disks: Vec<DiskSample>,
    pub mounts: Vec<MountSample>,
    pub net: Vec<NetSample>,
    pub battery: BatterySample,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemHistorySlot {
    pub ts: f64,
    pub used_bytes: u64,
    pub cached_bytes: u64,
    pub swap_used_bytes: u64,
    pub psi_some: Option<f64>,
    pub swap_in_s: Option<f64>,
    pub swap_out_s: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct MemHistory {
    cap: usize,
    buf: VecDeque<MemHistorySlot>,
}

impl Default for MemHistory {
    fn default() -> Self {
        Self::new(MEM_HISTORY_CAP)
    }
}

impl MemHistory {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            buf: VecDeque::with_capacity(cap),
        }
    }

    pub fn push(&mut self, slot: MemHistorySlot) {
        if self.buf.len() >= self.cap {
            self.buf.pop_front();
        }
        self.buf.push_back(slot);
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn items(&self) -> &VecDeque<MemHistorySlot> {
        &self.buf
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMemoryRow {
    pub app_id: String,
    pub size_bytes: u64,
    pub growth_bytes: Option<i64>,
    pub is_new: bool,
    pub launched: bool,
    pub proc_count: usize,
}

pub fn group_apps<'a>(
    procs: &'a [ProcEntry],
    own_pid: u32,
    own_app_id: Option<&str>,
) -> BTreeMap<String, Vec<&'a ProcEntry>> {
    let by_pid: HashMap<u32, &ProcEntry> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut groups: BTreeMap<String, Vec<&'a ProcEntry>> = BTreeMap::new();
    for p in procs {
        let mut app = p.app.clone();
        let mut cur = p;
        let mut hops = 0usize;
        while cur.pid != own_pid && app.is_none() && hops < APP_MEM_MAX_HOPS {
            if cur.ppid <= 1 {
                break;
            }
            let Some(&parent) = by_pid.get(&cur.ppid) else {
                break;
            };
            cur = parent;
            app = cur.app.clone();
            hops += 1;
        }
        if cur.pid == own_pid {
            app = own_app_id.map(ToString::to_string);
        }
        if let Some(id) = app {
            groups.entry(id).or_default().push(p);
        }
    }
    groups
}

#[derive(Debug, Clone)]
struct BaselineEntry {
    bytes: u64,
    members: BTreeSet<(u32, u64)>,
}

#[derive(Debug)]
pub struct AppMemoryTracker {
    own_pid: u32,
    own_app_id: Option<String>,
    opening: Option<BTreeSet<String>>,
    baseline: HashMap<String, BaselineEntry>,
    rebased: BTreeSet<String>,
    total_members: usize,
    rows: Vec<AppMemoryRow>,
    pub group_count: usize,
    pub baseline_count: usize,
    pub coverage_partial: bool,
}

impl AppMemoryTracker {
    pub fn new(own_pid: u32, own_app_id: Option<String>) -> Self {
        Self {
            own_pid,
            own_app_id,
            opening: None,
            baseline: HashMap::new(),
            rebased: BTreeSet::new(),
            total_members: 0,
            rows: Vec::new(),
            group_count: 0,
            baseline_count: 0,
            coverage_partial: false,
        }
    }

    pub fn reset(&mut self) {
        self.opening = None;
        self.baseline.clear();
        self.rebased.clear();
        self.total_members = 0;
        self.rows.clear();
        self.group_count = 0;
        self.baseline_count = 0;
        self.coverage_partial = false;
    }

    pub fn rows(&self) -> &[AppMemoryRow] {
        &self.rows
    }

    pub fn observe(&mut self, procs: &[ProcEntry]) {
        let grouped = group_apps(procs, self.own_pid, self.own_app_id.as_deref());
        let active_keys: BTreeSet<String> = grouped.keys().cloned().collect();

        // Evict disappeared groups cleanly so long runs never retain stale baselines.
        self.baseline.retain(|k, entry| {
            if active_keys.contains(k) {
                true
            } else {
                self.total_members = self.total_members.saturating_sub(entry.members.len());
                false
            }
        });
        self.rebased.retain(|k| active_keys.contains(k));

        if self.opening.is_none() {
            self.opening = Some(active_keys.clone());
        }

        let mut rows = Vec::with_capacity(grouped.len());
        let mut partial_cov = false;
        for (app_id, members) in &grouped {
            let size_bytes: u64 = members
                .iter()
                .map(|p| {
                    if p.private_bytes > 0 {
                        p.private_bytes
                    } else {
                        p.rss_bytes
                    }
                })
                .sum();
            let member_ids: BTreeSet<(u32, u64)> =
                members.iter().map(|p| (p.pid, p.start)).collect();
            let launched = members.iter().any(|p| {
                p.unit.as_deref().is_some_and(|u| {
                    u.starts_with("app-") && (u.ends_with(".scope") || u.ends_with(".service"))
                })
            });

            let mut growth = None;
            let is_new;
            let mut need_insert = false;

            if let Some(base) = self.baseline.get(app_id) {
                let overlaps = base.members.iter().any(|id| member_ids.contains(id));
                if overlaps {
                    growth = Some((size_bytes as i64) - (base.bytes as i64));
                    is_new = self.rebased.contains(app_id)
                        || !self.opening.as_ref().is_some_and(|o| o.contains(app_id));
                } else {
                    self.total_members = self.total_members.saturating_sub(base.members.len());
                    self.rebased.insert(app_id.clone());
                    is_new = true;
                    need_insert = true;
                }
            } else {
                is_new = !self.opening.as_ref().is_some_and(|o| o.contains(app_id));
                need_insert = true;
            }

            if need_insert {
                if self.baseline.len() < APP_MEM_MAX_GROUPS
                    && self.total_members + member_ids.len() <= APP_MEM_MAX_MEMBERS
                {
                    self.total_members += member_ids.len();
                    self.baseline.insert(
                        app_id.clone(),
                        BaselineEntry {
                            bytes: size_bytes,
                            members: member_ids,
                        },
                    );
                } else {
                    self.baseline.remove(app_id);
                    partial_cov = true;
                }
            }

            rows.push(AppMemoryRow {
                app_id: app_id.clone(),
                size_bytes,
                growth_bytes: growth,
                is_new,
                launched,
                proc_count: members.len(),
            });
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.size_bytes));
        self.group_count = rows.len();
        self.baseline_count = self.baseline.len();
        self.coverage_partial = partial_cov;
        self.rows = rows;
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct RawCpuCounters {
    user: u64,
    nice: u64,
    system: u64,
    idle: u64,
    iowait: u64,
    irq: u64,
    softirq: u64,
    steal: u64,
}

impl RawCpuCounters {
    fn total(self) -> u64 {
        self.user
            + self.nice
            + self.system
            + self.idle
            + self.iowait
            + self.irq
            + self.softirq
            + self.steal
    }

    fn delta_pct(self, prev: Self) -> (f64, f64, f64, f64) {
        let dt = self.total().saturating_sub(prev.total());
        if dt == 0 {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let d_user = (self.user + self.nice).saturating_sub(prev.user + prev.nice);
        let d_sys = (self.system + self.irq + self.softirq)
            .saturating_sub(prev.system + prev.irq + prev.softirq);
        let d_iow = self.iowait.saturating_sub(prev.iowait);
        let d_idle = (self.idle + self.iowait).saturating_sub(prev.idle + prev.iowait);
        let fdt = dt as f64;
        let tot = ((dt.saturating_sub(d_idle)) as f64 / fdt * 100.0).clamp(0.0, 100.0);
        let u = (d_user as f64 / fdt * 100.0).clamp(0.0, 100.0);
        let s = (d_sys as f64 / fdt * 100.0).clamp(0.0, 100.0);
        let w = (d_iow as f64 / fdt * 100.0).clamp(0.0, 100.0);
        (tot, u, s, w)
    }
}

#[derive(Debug, Clone, Copy)]
struct DiskCounters {
    sectors_r: u64,
    sectors_w: u64,
    reads_completed: u64,
    writes_completed: u64,
    io_ms: u64,
    weighted_io_ms: u64,
}

#[derive(Debug, Clone, Copy)]
struct NetCounters {
    rx_bytes: u64,
    tx_bytes: u64,
}

pub struct TelemetrySampler {
    sysfs: SysfsBackend,
    prev_ts: Option<f64>,
    prev_cpu_total: Option<RawCpuCounters>,
    prev_cpu_cores: Vec<RawCpuCounters>,
    prev_ctxt_intr: Option<(f64, u64, u64)>,
    prev_throttle_events: Option<u64>,
    prev_rapl: Option<(f64, u64)>,
    prev_vmstat: Option<(f64, u64, u64)>,
    prev_disks: HashMap<String, DiskCounters>,
    cached_nvme_smart: HashMap<String, (f64, NvmeSmartSummary)>,
    prev_net: HashMap<String, NetCounters>,
    prev_rc6_ms: Option<(f64, u64)>,
    prev_drm_engines: HashMap<(u32, String), (f64, u64)>,
    cached_drm_fds: Vec<(u32, Vec<std::path::PathBuf>)>,
    last_drm_fd_scan: f64,
    cached_governor: Option<String>,
    cached_epp: Option<String>,
    cached_turbo_enabled: Option<bool>,
    cached_policy_groups: Vec<CpuPolicyGroup>,
    fan_peaks: BTreeMap<String, u32>,
    nvml: Box<dyn NvmlProvider>,
    nvml_session_shutdown_cb: Option<Box<dyn Fn() + Send + Sync>>,
}

impl TelemetrySampler {
    pub fn new(sysfs: SysfsBackend) -> Self {
        Self::with_nvml(sysfs, Box::new(NvmlSession::new()), None)
    }

    pub fn with_nvml(
        sysfs: SysfsBackend,
        nvml: Box<dyn NvmlProvider>,
        shutdown_cb: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> Self {
        Self {
            sysfs,
            prev_ts: None,
            prev_cpu_total: None,
            prev_cpu_cores: Vec::new(),
            prev_ctxt_intr: None,
            prev_throttle_events: None,
            prev_rapl: None,
            prev_vmstat: None,
            prev_disks: HashMap::new(),
            cached_nvme_smart: HashMap::new(),
            prev_net: HashMap::new(),
            prev_rc6_ms: None,
            prev_drm_engines: HashMap::new(),
            cached_drm_fds: Vec::new(),
            last_drm_fd_scan: -100.0,
            cached_governor: None,
            cached_epp: None,
            cached_turbo_enabled: None,
            cached_policy_groups: Vec::new(),
            fan_peaks: BTreeMap::new(),
            nvml,
            nvml_session_shutdown_cb: shutdown_cb,
        }
    }

    pub fn cached_net_ifaces(&self) -> usize {
        self.prev_net.len()
    }

    pub fn read_static_info(&self) -> StaticSystemInfo {
        let root = self.sysfs.root();
        let cpuinfo = fs::read_to_string(root.join("proc/cpuinfo")).unwrap_or_default();
        let mut cpu_model = String::new();
        let mut logical = 0u32;
        let mut cores = BTreeSet::new();
        for line in cpuinfo.lines() {
            if let Some(rest) = line.strip_prefix("model name") {
                if cpu_model.is_empty() {
                    if let Some((_, val)) = rest.split_once(':') {
                        cpu_model = val.trim().to_string();
                    }
                }
            } else if line.starts_with("processor") {
                logical += 1;
            } else if let Some(rest) = line.strip_prefix("core id") {
                if let Some((_, val)) = rest.split_once(':') {
                    if let Ok(cid) = val.trim().parse::<u32>() {
                        cores.insert(cid);
                    }
                }
            }
        }
        let physical = if cores.is_empty() {
            logical
        } else {
            cores.len() as u32
        };

        let cpu_caches = self.read_cpu_caches();
        let (mem_total, swap_total) = self.read_mem_totals();

        let devs = self.sysfs.display_devices();
        let igpu = devs
            .iter()
            .filter(|d| {
                d.vendor.eq_ignore_ascii_case("0x8086") || d.vendor.eq_ignore_ascii_case("0x1002")
            })
            .min_by_key(|d| {
                let boot = read_trimmed(&d.dir.join("boot_vga")).as_deref() == Some("1");
                let bus0 = d.addr.starts_with("0000:00:");
                (!boot, !bus0, d.addr.clone())
            });
        let dgpu = devs
            .iter()
            .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"));

        let os_release = fs::read_to_string(root.join("etc/os-release")).unwrap_or_default();
        let os_name = os_release
            .lines()
            .find_map(|l| l.strip_prefix("PRETTY_NAME="))
            .map(|s| s.trim_matches('"').to_string())
            .unwrap_or_else(|| "Linux".into());
        let hostname = read_trimmed(&root.join("proc/sys/kernel/hostname")).unwrap_or_default();
        let kernel = read_trimmed(&root.join("proc/sys/kernel/osrelease")).unwrap_or_default();

        let igpu_name = igpu.map(|d| {
            lookup_pci_device_name(&d.vendor, &d.device)
                .unwrap_or_else(|| format!("{} GPU", d.driver.as_deref().unwrap_or("Integrated")))
        });
        let dgpu_name = dgpu.map(|d| {
            lookup_pci_device_name(&d.vendor, &d.device)
                .unwrap_or_else(|| format!("NVIDIA Discrete GPU ({})", d.addr))
        });

        StaticSystemInfo {
            cpu_model,
            cpu_cores_physical: physical,
            cpu_cores_logical: logical,
            cpu_caches,
            mem_total_bytes: mem_total,
            swap_total_bytes: swap_total,
            igpu_name,
            igpu_driver: igpu.and_then(|d| d.driver.clone()),
            igpu_pci_addr: igpu.map(|d| d.addr.clone()),
            dgpu_name,
            dgpu_driver: dgpu.and_then(|d| d.driver.clone()),
            dgpu_pci_addr: dgpu.map(|d| d.addr.clone()),
            dgpu_vram_total_bytes: None,
            dgpu_max_gr_mhz: None,
            hostname,
            kernel,
            os_name,
        }
    }

    pub fn sample(
        &mut self,
        now_s: f64,
        want_vmstat: bool,
        want_policy: bool,
    ) -> TelemetrySnapshot {
        let dt = self
            .prev_ts
            .map(|t| (now_s - t).clamp(0.05, 60.0))
            .unwrap_or(1.0);
        let root = self.sysfs.root().to_path_buf();
        let uptime_s = read_trimmed(&root.join("proc/uptime"))
            .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
            .unwrap_or(0.0);

        let fans = self.sample_fans_sensors(&root);
        let cpu = self.sample_cpu(
            &root,
            now_s,
            dt,
            want_policy,
            fans.cpu_temp_c,
            &fans.readings,
        );
        let mem = self.sample_mem(&root, now_s, dt, want_vmstat, fans.memory_temp_c);
        let dgpu = self.sample_dgpu(now_s);
        let igpu = self.sample_igpu(&root, now_s, dt);
        let disks = self.sample_disks(&root, dt);
        let mounts = self.sample_mounts(&root);
        let net = self.sample_net(&root, dt);

        let (bat_pct, bat_status, bat_power) = self.sysfs.read_battery_snapshot();
        let bat_voltage = self
            .sysfs
            .battery_dir()
            .and_then(|b| read_i64(&b.join("voltage_now")))
            .map(|uv| (uv.abs() as f64) / 1_000_000.0);
        let battery = BatterySample {
            present: self.sysfs.battery_dir().is_some(),
            on_ac: self.sysfs.on_ac(),
            percent: bat_pct,
            status: bat_status,
            power_w: bat_power,
            voltage_v: bat_voltage,
            charge_limit: self.sysfs.get_battery_threshold().ok(),
        };

        let mut fans_out = fans;
        fans_out.dgpu_temp_c = dgpu.temp_c;
        self.prev_ts = Some(now_s);

        TelemetrySnapshot {
            ts: now_s,
            uptime_s,
            cpu,
            mem,
            dgpu,
            igpu,
            fans: fans_out,
            disks,
            mounts,
            net,
            battery,
        }
    }

    fn read_cpu_caches(&self) -> Vec<CacheLevelInfo> {
        let cpu_base = self.sysfs.root().join("sys/devices/system/cpu");
        let Ok(cpu_rd) = fs::read_dir(&cpu_base) else {
            return Vec::new();
        };
        let mut cpu_dirs: Vec<std::path::PathBuf> = cpu_rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    n.strip_prefix("cpu")
                        .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
                })
            })
            .collect();
        cpu_dirs.sort();
        let mut seen_shared = BTreeSet::<(u32, String, String, u64)>::new();
        let mut by_key = BTreeMap::<(u32, String), CacheLevelInfo>::new();
        for cdir in cpu_dirs {
            let Ok(rd) = fs::read_dir(cdir.join("cache")) else {
                continue;
            };
            for ent in rd.flatten() {
                let p = ent.path();
                if !p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("index"))
                {
                    continue;
                }
                let Some(level) = read_i64(&p.join("level")).map(|v| v as u32) else {
                    continue;
                };
                let kind = read_trimmed(&p.join("type")).unwrap_or_default();
                let raw_size = read_trimmed(&p.join("size")).unwrap_or_default();
                let kb = parse_size_kb(&raw_size).unwrap_or(0);
                if kb == 0 {
                    continue;
                }
                let shared = read_trimmed(&p.join("shared_cpu_list")).unwrap_or_else(|| {
                    cdir.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                });
                if !seen_shared.insert((level, kind.clone(), shared, kb)) {
                    continue;
                }
                by_key
                    .entry((level, kind.clone()))
                    .and_modify(|e| {
                        e.count += 1;
                        e.size_kb += kb;
                    })
                    .or_insert(CacheLevelInfo {
                        level,
                        kind,
                        size_kb: kb,
                        count: 1,
                    });
            }
        }
        by_key.into_values().collect()
    }

    fn read_mem_totals(&self) -> (u64, u64) {
        let txt = fs::read_to_string(self.sysfs.root().join("proc/meminfo")).unwrap_or_default();
        let mut tot = 0u64;
        let mut swap = 0u64;
        for line in txt.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                tot = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0)
                    * 1024;
            } else if let Some(rest) = line.strip_prefix("SwapTotal:") {
                swap = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0)
                    * 1024;
            }
        }
        (tot, swap)
    }

    fn parse_stat_line(line: &str) -> Option<RawCpuCounters> {
        let mut parts = line.split_whitespace();
        let _label = parts.next()?;
        let nums: Vec<u64> = parts.filter_map(|s| s.parse::<u64>().ok()).collect();
        if nums.len() < 4 {
            return None;
        }
        Some(RawCpuCounters {
            user: nums[0],
            nice: nums[1],
            system: nums[2],
            idle: nums[3],
            iowait: nums.get(4).copied().unwrap_or(0),
            irq: nums.get(5).copied().unwrap_or(0),
            softirq: nums.get(6).copied().unwrap_or(0),
            steal: nums.get(7).copied().unwrap_or(0),
        })
    }

    fn sample_cpu(
        &mut self,
        root: &Path,
        now_s: f64,
        _dt: f64,
        want_policy: bool,
        temp_c: Option<f64>,
        readings: &[TempReading],
    ) -> CpuSample {
        let stat_txt = fs::read_to_string(root.join("proc/stat")).unwrap_or_default();
        let mut cur_tot = None;
        let mut cur_cores = Vec::new();
        let mut ctxt_total = 0u64;
        let mut intr_total = 0u64;
        for line in stat_txt.lines() {
            if line.starts_with("cpu ") {
                cur_tot = Self::parse_stat_line(line);
            } else if let Some(after) = line.strip_prefix("cpu") {
                if after.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                    if let Some(c) = Self::parse_stat_line(line) {
                        cur_cores.push(c);
                    }
                }
            } else if let Some(rest) = line.strip_prefix("ctxt ") {
                ctxt_total = rest.trim().parse::<u64>().unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("intr ") {
                intr_total = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
            }
        }
        let (total_pct, user_pct, sys_pct, iowait_pct) = match (cur_tot, self.prev_cpu_total) {
            (Some(cur), Some(prev)) => cur.delta_pct(prev),
            _ => (0.0, 0.0, 0.0, 0.0),
        };
        if let Some(c) = cur_tot {
            self.prev_cpu_total = Some(c);
        }

        let (ctx_switches_s, interrupts_s) = match self
            .prev_ctxt_intr
            .replace((now_s, ctxt_total, intr_total))
        {
            Some((pt, pc, pi)) if (now_s - pt) > 0.05 && ctxt_total >= pc && intr_total >= pi => {
                let el = now_s - pt;
                (
                    Some((ctxt_total - pc) as f64 / el),
                    Some((intr_total - pi) as f64 / el),
                )
            }
            _ => (None, None),
        };

        // Map P-core / E-core types from Intel hybrid PMU cpulist if exposed
        let p_cpus = parse_cpu_list_set(
            &read_trimmed(&root.join("sys/devices/cpu_core/cpus")).unwrap_or_default(),
        );
        let e_cpus = parse_cpu_list_set(
            &read_trimmed(&root.join("sys/devices/cpu_atom/cpus")).unwrap_or_default(),
        );
        let core_temps: HashMap<usize, f64> = readings
            .iter()
            .filter_map(|r| {
                let rest = r.label.strip_prefix("Core ")?;
                let cid = rest.trim().parse::<usize>().ok()?;
                Some((cid, r.temp_c))
            })
            .collect();

        let mut per_core = Vec::with_capacity(cur_cores.len());
        let mut mhz_sum = 0.0;
        let mut mhz_n = 0usize;
        let mut core_throttle_events = 0u64;
        let mut package_throttle_events = 0u64;
        let mut throttle_time_ms = 0u64;
        let mut seen_core_throttle: BTreeSet<(i64, usize)> = BTreeSet::new();
        let mut seen_pkg_throttle: BTreeSet<i64> = BTreeSet::new();

        for (idx, cur) in cur_cores.iter().enumerate() {
            let (t, u, s, w) = self
                .prev_cpu_cores
                .get(idx)
                .map(|&prev| cur.delta_pct(prev))
                .unwrap_or((0.0, 0.0, 0.0, 0.0));
            let cdir = root.join(format!("sys/devices/system/cpu/cpu{idx}"));
            let mhz =
                read_i64(&cdir.join("cpufreq/scaling_cur_freq")).map(|khz| (khz as f64) / 1000.0);
            if let Some(m) = mhz {
                mhz_sum += m;
                mhz_n += 1;
            }
            let core_type = if p_cpus.contains(&idx) {
                Some("P".into())
            } else if e_cpus.contains(&idx) {
                Some("E".into())
            } else {
                None
            };
            let phys_id = read_i64(&cdir.join("topology/core_id")).map(|v| v as usize);
            let ctemp = phys_id.and_then(|cid| core_temps.get(&cid).copied());

            let tt_dir = cdir.join("thermal_throttle");
            let pkg_id = read_i64(&cdir.join("topology/physical_package_id")).unwrap_or(0);
            let core_dedup_key = (pkg_id, phys_id.unwrap_or(idx));
            if seen_core_throttle.insert(core_dedup_key) {
                if let Some(cnt) = read_i64(&tt_dir.join("core_throttle_count")) {
                    core_throttle_events = core_throttle_events.saturating_add(cnt.max(0) as u64);
                }
                if let Some(ms) = read_i64(&tt_dir.join("core_throttle_total_time_ms")) {
                    throttle_time_ms = throttle_time_ms.saturating_add(ms.max(0) as u64);
                }
            }
            if seen_pkg_throttle.insert(pkg_id) {
                if let Some(cnt) = read_i64(&tt_dir.join("package_throttle_count")) {
                    package_throttle_events =
                        package_throttle_events.saturating_add(cnt.max(0) as u64);
                }
                if let Some(ms) = read_i64(&tt_dir.join("package_throttle_total_time_ms")) {
                    throttle_time_ms = throttle_time_ms.saturating_add(ms.max(0) as u64);
                }
            }

            per_core.push(CpuCoreTick {
                total_pct: t,
                user_pct: u,
                sys_pct: s,
                iowait_pct: w,
                mhz,
                core_type,
                core_id: phys_id.map(|id| id as u32),
                temp_c: ctemp,
            });
        }
        self.prev_cpu_cores = cur_cores;
        let avg_mhz = if mhz_n > 0 {
            Some(mhz_sum / (mhz_n as f64))
        } else {
            None
        };

        let mut load_1 = 0.0;
        let mut load_5 = 0.0;
        let mut load_15 = 0.0;
        let mut runnable_threads = None;
        let mut total_threads = None;
        if let Some(s) = read_trimmed(&root.join("proc/loadavg")) {
            let parts: Vec<&str> = s.split_whitespace().collect();
            load_1 = parts.first().and_then(|x| x.parse().ok()).unwrap_or(0.0);
            load_5 = parts.get(1).and_then(|x| x.parse().ok()).unwrap_or(0.0);
            load_15 = parts.get(2).and_then(|x| x.parse().ok()).unwrap_or(0.0);
            if let Some(rt) = parts.get(3).and_then(|x| x.split_once('/')) {
                runnable_threads = rt.0.parse::<u32>().ok();
                total_threads = rt.1.parse::<u32>().ok();
            }
        }

        if want_policy || self.cached_governor.is_none() {
            if let Some(g) =
                read_trimmed(&root.join("sys/devices/system/cpu/cpufreq/policy0/scaling_governor"))
            {
                self.cached_governor = Some(g);
            }
            if let Some(e) = self.sysfs.get_cpu_epp() {
                self.cached_epp = Some(e);
            }
            if let Some(t) = self.sysfs.get_turbo_boost() {
                self.cached_turbo_enabled = Some(t);
            }
            self.cached_policy_groups = read_policy_groups(root);
        }

        let driver =
            read_trimmed(&root.join("sys/devices/system/cpu/cpufreq/policy0/scaling_driver"));
        let pstate_status = read_trimmed(&root.join("sys/devices/system/cpu/intel_pstate/status"));
        let min_mhz =
            read_i64(&root.join("sys/devices/system/cpu/cpufreq/policy0/cpuinfo_min_freq"))
                .map(|k| (k as f64) / 1000.0);
        let max_mhz = self
            .cached_policy_groups
            .iter()
            .filter_map(|g| g.max_mhz.map(f64::from))
            .fold(None::<f64>, |acc, v| Some(acc.map_or(v, |a| a.max(v))))
            .or_else(|| {
                read_i64(&root.join("sys/devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq"))
                    .map(|k| (k as f64) / 1000.0)
            });

        let rapl_path = root.join("sys/class/powercap/intel-rapl:0/energy_uj");
        let max_range_uj =
            read_i64(&root.join("sys/class/powercap/intel-rapl:0/max_energy_range_uj"))
                .map(|v| v.max(0) as u64)
                .unwrap_or(0);
        let mut rapl_root_only = false;
        let package_power_w = match fs::read_to_string(&rapl_path) {
            Ok(txt) => txt.trim().parse::<u64>().ok().and_then(|u| {
                let prev = self.prev_rapl.replace((now_s, u));
                if let Some((pt, pu)) = prev {
                    let el = now_s - pt;
                    if el > 0.05 {
                        let du = if u >= pu {
                            u - pu
                        } else if max_range_uj > pu {
                            (max_range_uj - pu) + u
                        } else {
                            return None;
                        };
                        return Some((du as f64) / (el * 1_000_000.0));
                    }
                }
                None
            }),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                rapl_root_only = true;
                None
            }
            Err(_) => None,
        };

        let throttle_events = core_throttle_events.saturating_add(package_throttle_events);
        let throttle_active = match self.prev_throttle_events.replace(throttle_events) {
            Some(prev) => throttle_events > prev,
            None => false,
        };

        CpuSample {
            total_pct,
            user_pct,
            sys_pct,
            iowait_pct,
            per_core,
            avg_mhz,
            governor: self.cached_governor.clone(),
            epp: self.cached_epp.clone(),
            turbo_enabled: self.cached_turbo_enabled,
            package_power_w,
            temp_c,
            load_1,
            load_5,
            load_15,
            driver,
            pstate_status,
            min_mhz,
            max_mhz,
            policy_groups: self.cached_policy_groups.clone(),
            runnable_threads,
            total_threads,
            ctx_switches_s,
            interrupts_s,
            rapl_root_only,
            throttle_events,
            core_throttle_events,
            package_throttle_events,
            throttle_time_ms,
            throttle_active,
        }
    }

    fn sample_mem(
        &mut self,
        root: &Path,
        now_s: f64,
        _dt: f64,
        want_vmstat: bool,
        dimm_temp_c: Option<f64>,
    ) -> MemSample {
        let mut map = HashMap::<String, u64>::new();
        let mem_txt = fs::read_to_string(root.join("proc/meminfo")).unwrap_or_default();
        for line in mem_txt.lines() {
            if let Some((k, rest)) = line.split_once(':') {
                if let Some(kb) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok())
                {
                    map.insert(k.to_string(), kb * 1024);
                }
            }
        }
        let get = |k: &str| map.get(k).copied().unwrap_or(0);
        let total = get("MemTotal");
        let avail = get("MemAvailable");
        let swap_total = get("SwapTotal");
        let swap_free = get("SwapFree");
        let page_size = (rustix::param::page_size() as f64).max(4096.0);

        let psi = fs::read_to_string(root.join("proc/pressure/memory")).unwrap_or_default();
        let (psi_some, psi_full) = parse_psi(&psi);

        let (swap_in_pages_s, swap_out_pages_s) = if want_vmstat {
            let vm_txt = fs::read_to_string(root.join("proc/vmstat")).unwrap_or_default();
            let mut pswpin = 0u64;
            let mut pswpout = 0u64;
            for line in vm_txt.lines() {
                if let Some(rest) = line.strip_prefix("pswpin ") {
                    pswpin = rest.trim().parse::<u64>().unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("pswpout ") {
                    pswpout = rest.trim().parse::<u64>().unwrap_or(0);
                }
            }
            let prev = self.prev_vmstat.replace((now_s, pswpin, pswpout));
            if let Some((pt, pi, po)) = prev {
                let el = now_s - pt;
                if el > 0.05 && pswpin >= pi && pswpout >= po {
                    (
                        Some((pswpin - pi) as f64 / el),
                        Some((pswpout - po) as f64 / el),
                    )
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            }
        } else {
            self.prev_vmstat = None;
            (None, None)
        };

        let mut zram_devices = Vec::new();
        let mut zram_orig_tot = 0u64;
        let mut zram_compr_tot = 0u64;
        if let Ok(rd) = fs::read_dir(root.join("sys/block")) {
            let mut zdirs: Vec<std::path::PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("zram"))
                })
                .collect();
            zdirs.sort();
            for zd in zdirs {
                if let Some(s) = read_trimmed(&zd.join("mm_stat")) {
                    let nums: Vec<u64> = s
                        .split_whitespace()
                        .filter_map(|t| t.parse::<u64>().ok())
                        .collect();
                    if nums.len() >= 2 {
                        let orig = nums[0];
                        let compr = nums[1];
                        let mem_used = nums.get(2).copied().unwrap_or(compr);
                        if orig > 0 || compr > 0 {
                            zram_orig_tot = zram_orig_tot.saturating_add(orig);
                            zram_compr_tot = zram_compr_tot.saturating_add(compr);
                            zram_devices.push(ZramDeviceSample {
                                name: zd
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned(),
                                orig_bytes: orig,
                                compr_bytes: compr,
                                mem_used_total: mem_used,
                            });
                        }
                    }
                }
            }
        }
        let zram_orig_bytes = (!zram_devices.is_empty()).then_some(zram_orig_tot);
        let zram_compr_bytes = (!zram_devices.is_empty()).then_some(zram_compr_tot);

        let zswap_meminfo_bytes = map.get("Zswap").copied();
        let zswap_swapped_bytes = map.get("Zswapped").copied();
        let zswap_stored_bytes = read_i64(&root.join("sys/kernel/debug/zswap/stored_pages"))
            .map(|p| (p.max(0) as u64) * 4096)
            .or(zswap_swapped_bytes);
        let zswap_pool_bytes = read_i64(&root.join("sys/kernel/debug/zswap/pool_total_size"))
            .map(|b| b.max(0) as u64)
            .or(zswap_meminfo_bytes);

        let active_anon = get("Active(anon)");
        let inactive_anon = get("Inactive(anon)");
        let active_file = get("Active(file)");
        let inactive_file = get("Inactive(file)");

        MemSample {
            total_bytes: total,
            available_bytes: avail,
            used_bytes: total.saturating_sub(avail),
            active_anon_bytes: active_anon,
            active_file_bytes: active_file,
            anon_bytes: active_anon.saturating_add(inactive_anon),
            file_bytes: active_file.saturating_add(inactive_file),
            shmem_bytes: get("Shmem"),
            sreclaimable_bytes: get("SReclaimable"),
            sunreclaim_bytes: get("SUnreclaim"),
            dirty_bytes: get("Dirty"),
            writeback_bytes: get("Writeback"),
            committed_as_bytes: get("Committed_AS"),
            commit_limit_bytes: get("CommitLimit"),
            page_tables_bytes: get("PageTables"),
            kernel_stack_bytes: get("KernelStack"),
            swap_cached_bytes: get("SwapCached"),
            buffers_bytes: get("Buffers"),
            cached_bytes: get("Cached"),
            slab_bytes: get("Slab"),
            swap_total_bytes: swap_total,
            swap_used_bytes: swap_total.saturating_sub(swap_free),
            swap_in_pages_s,
            swap_out_pages_s,
            swap_in_bps: swap_in_pages_s.map(|p| p * page_size),
            swap_out_bps: swap_out_pages_s.map(|p| p * page_size),
            psi_some_avg10: psi_some,
            psi_full_avg10: psi_full,
            zram_orig_bytes,
            zram_compr_bytes,
            zram_devices,
            zswap_stored_bytes,
            zswap_pool_bytes,
            zswap_meminfo_bytes,
            zswap_swapped_bytes,
            dimm_temp_c,
        }
    }

    fn sample_dgpu(&mut self, now_s: f64) -> DgpuSample {
        let Some(dev) = self
            .sysfs
            .display_devices()
            .into_iter()
            .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"))
        else {
            if let Some(cb) = &self.nvml_session_shutdown_cb {
                cb();
            }
            return DgpuSample::default();
        };
        let pci_name = lookup_pci_device_name(&dev.vendor, &dev.device);
        let (rt, pstate) = SysfsBackend::runtime_state(&dev.dir);
        let active = rt.as_deref() == Some("active");
        if !active {
            if let Some(cb) = &self.nvml_session_shutdown_cb {
                cb();
            }
            self.nvml.shutdown_if_open();
            let state_label: String = match rt.as_deref() {
                Some("suspended") => "suspended",
                Some("error") => "lost",
                Some("unsupported") => "unsupported",
                other => other.unwrap_or("sleeping"),
            }
            .to_string();
            return DgpuSample {
                present: true,
                pci_addr: Some(dev.addr),
                runtime_status: rt,
                power_state: pstate,
                state_label: Some(state_label),
                active: false,
                name: pci_name,
                driver_version: None,
                ..Default::default()
            };
        }
        let snap: Option<NvmlSnapshot> = self.nvml.query_active(&dev.addr);
        match snap {
            Some(s) => DgpuSample {
                present: true,
                pci_addr: Some(dev.addr),
                runtime_status: rt,
                power_state: pstate,
                state_label: Some(match s.source.as_deref() {
                    Some("idle-released") => "idle-released".into(),
                    Some("cached") => "cached".into(),
                    _ => "active".into(),
                }),
                active: true,
                name: s.name.or(pci_name),
                driver_version: s.driver_version,
                util_pct: s.util_pct,
                mem_util_pct: s.mem_util_pct,
                enc_util_pct: s.enc_util_pct,
                dec_util_pct: s.dec_util_pct,
                vram_used_bytes: s.vram_used_bytes,
                vram_total_bytes: s.vram_total_bytes,
                gr_mhz: s.gr_mhz,
                mem_mhz: s.mem_mhz,
                max_gr_mhz: s.max_gr_mhz,
                fan_pct: s.fan_pct,
                pcie_gen: s.pcie_gen,
                pcie_width: s.pcie_width,
                pcie_max_gen: s.pcie_max_gen,
                pcie_max_width: s.pcie_max_width,
                source: s.source,
                temp_c: s.temp_c,
                power_w: s.power_w,
                power_limit_w: s.power_limit_w,
                pstate: s.pstate,
                processes: s.processes,
            },
            None => {
                let _ = now_s;
                DgpuSample {
                    present: true,
                    pci_addr: Some(dev.addr),
                    runtime_status: rt,
                    power_state: pstate,
                    state_label: Some("active".into()),
                    active: true,
                    name: pci_name,
                    ..Default::default()
                }
            }
        }
    }

    fn sample_igpu(&mut self, root: &Path, now_s: f64, _dt: f64) -> IgpuSample {
        let Some(dev) = self
            .sysfs
            .display_devices()
            .into_iter()
            .filter(|d| {
                d.vendor.eq_ignore_ascii_case("0x8086") || d.vendor.eq_ignore_ascii_case("0x1002")
            })
            .min_by_key(|d| {
                let boot = read_trimmed(&d.dir.join("boot_vga")).as_deref() == Some("1");
                let bus0 = d.addr.starts_with("0000:00:");
                (!boot, !bus0, d.addr.clone())
            })
        else {
            return IgpuSample::default();
        };
        let igpu_name = lookup_pci_device_name(&dev.vendor, &dev.device);
        let is_xe = dev.driver.as_deref() == Some("xe");
        let is_amd = dev.vendor.eq_ignore_ascii_case("0x1002");

        let drm_dir = dev.dir.join("drm");
        let card_dir = fs::read_dir(&drm_dir).ok().and_then(|rd| {
            rd.flatten().map(|e| e.path()).find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("card"))
            })
        });

        let mut act_mhz = None;
        let mut req_mhz = None;
        let mut min_mhz = None;
        let mut max_mhz = None;
        let mut rc6_pct = None;
        let mut awake_pct = None;
        let mut throttling = Vec::new();

        if let Some(ref cdir) = card_dir {
            if is_xe {
                let f0 = dev.dir.join("tile0/gt0/freq0");
                act_mhz = read_i64(&f0.join("act_freq")).map(|v| v as u32);
                req_mhz = read_i64(&f0.join("cur_freq")).map(|v| v as u32);
                min_mhz = read_i64(&f0.join("min_freq")).map(|v| v as u32);
                max_mhz = read_i64(&f0.join("max_freq")).map(|v| v as u32);
                if let Some(ms) = read_i64(&dev.dir.join("tile0/gt0/gtidle/idle_residency_ms")) {
                    let u = ms.max(0) as u64;
                    if let Some((pt, pms)) = self.prev_rc6_ms.replace((now_s, u)) {
                        let el_ms = (now_s - pt) * 1000.0;
                        if el_ms > 50.0 && u >= pms {
                            let r = ((u - pms) as f64 / el_ms * 100.0).clamp(0.0, 100.0);
                            rc6_pct = Some(r);
                            awake_pct = Some((100.0 - r).clamp(0.0, 100.0));
                        }
                    }
                }
            } else if !is_amd {
                act_mhz = read_i64(&cdir.join("gt_act_freq_mhz"))
                    .or_else(|| read_i64(&cdir.join("gt/gt0/rps_act_freq_mhz")))
                    .map(|v| v as u32);
                req_mhz = read_i64(&cdir.join("gt_cur_freq_mhz"))
                    .or_else(|| read_i64(&cdir.join("gt/gt0/rps_cur_freq_mhz")))
                    .map(|v| v as u32);
                min_mhz = read_i64(&cdir.join("gt_min_freq_mhz"))
                    .or_else(|| read_i64(&cdir.join("gt/gt0/rps_min_freq_mhz")))
                    .map(|v| v as u32);
                max_mhz = read_i64(&cdir.join("gt_max_freq_mhz"))
                    .or_else(|| read_i64(&cdir.join("gt/gt0/rps_max_freq_mhz")))
                    .map(|v| v as u32);
                if let Some(ms) = read_i64(&cdir.join("gt/gt0/rc6_residency_ms")) {
                    let u = ms.max(0) as u64;
                    if let Some((pt, pms)) = self.prev_rc6_ms.replace((now_s, u)) {
                        let el_ms = (now_s - pt) * 1000.0;
                        if el_ms > 50.0 && u >= pms {
                            let r = ((u - pms) as f64 / el_ms * 100.0).clamp(0.0, 100.0);
                            rc6_pct = Some(r);
                            awake_pct = Some((100.0 - r).clamp(0.0, 100.0));
                        }
                    }
                }
                for (flag, lbl) in [
                    ("throttle_reason_pl1", "PL1"),
                    ("throttle_reason_pl2", "PL2"),
                    ("throttle_reason_thermal", "Thermal"),
                    ("throttle_reason_prochot", "PROCHOT"),
                ] {
                    if read_i64(&cdir.join("gt/gt0").join(flag)).is_some_and(|v| v > 0) {
                        throttling.push(lbl.into());
                    }
                }
            }
        }

        let rt_active = match read_trimmed(&dev.dir.join("power/runtime_status")).as_deref() {
            Some(s) => s == "active",
            None => true,
        };
        let temp_c = rt_active.then(|| read_pci_hwmon_temp(&dev.dir)).flatten();
        let pcie_link = if rt_active {
            match (
                read_trimmed(&dev.dir.join("current_link_speed")),
                read_trimmed(&dev.dir.join("current_link_width")),
            ) {
                (Some(spd), Some(wid)) if !spd.is_empty() && !wid.is_empty() => {
                    Some(format!("{spd} x{wid}"))
                }
                _ => None,
            }
        } else {
            None
        };

        let (clients, engines, client_count) = self.sample_drm_fdinfo(root, &dev.addr, now_s);
        let render_busy_pct = engines
            .get("Render")
            .copied()
            .or_else(|| {
                if is_amd && rt_active {
                    read_i64(&dev.dir.join("gpu_busy_percent")).map(|v| v.clamp(0, 100) as f64)
                } else {
                    None
                }
            })
            .or_else(|| {
                if clients.is_empty() {
                    None
                } else {
                    Some(
                        clients
                            .iter()
                            .map(|c| c.render_pct)
                            .sum::<f64>()
                            .clamp(0.0, 100.0),
                    )
                }
            });

        IgpuSample {
            present: true,
            name: igpu_name,
            pci_addr: Some(dev.addr),
            driver: dev.driver,
            act_mhz,
            req_mhz,
            min_mhz,
            max_mhz,
            render_busy_pct,
            awake_pct,
            rc6_pct,
            temp_c,
            engines,
            throttling,
            pcie_link,
            client_count,
            clients,
        }
    }

    fn sample_drm_fdinfo(
        &mut self,
        root: &Path,
        igpu_pci: &str,
        now_s: f64,
    ) -> (Vec<DrmClientEntry>, BTreeMap<String, f64>, usize) {
        const RESCAN_S: f64 = 10.0;
        if (now_s - self.last_drm_fd_scan) >= RESCAN_S {
            self.last_drm_fd_scan = now_s;
            let pids: Vec<u32> = fs::read_dir(root.join("proc"))
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
                .collect();
            self.cached_drm_fds = pids
                .into_iter()
                .filter_map(|pid| {
                    let fdinfo_dir = root.join(format!("proc/{pid}/fdinfo"));
                    let rd = fs::read_dir(fdinfo_dir).ok()?;
                    let mut paths = Vec::new();
                    for ent in rd.flatten() {
                        let p = ent.path();
                        if let Ok(txt) = fs::read_to_string(&p) {
                            if txt.contains("drm-driver:") {
                                paths.push(p);
                            }
                        }
                    }
                    if paths.is_empty() {
                        None
                    } else {
                        Some((pid, paths))
                    }
                })
                .collect();
        }

        // Deduplicate by (pid, drm-client-id) taking max per engine, and filter to igpu_pci.
        let per_pid: Vec<(u32, String, BTreeMap<String, u64>, usize)> = self
            .cached_drm_fds
            .iter()
            .filter_map(|(pid, paths)| {
                let mut by_client: HashMap<String, BTreeMap<String, u64>> = HashMap::new();
                for (fd_idx, p) in paths.iter().enumerate() {
                    let Ok(txt) = fs::read_to_string(p) else {
                        continue;
                    };
                    if !txt.contains("drm-driver:") {
                        continue;
                    }
                    let mut pdev: Option<&str> = None;
                    let mut client_id: Option<String> = None;
                    let mut engs: BTreeMap<String, u64> = BTreeMap::new();
                    for line in txt.lines() {
                        if let Some(rest) = line.strip_prefix("drm-pdev:") {
                            pdev = Some(rest.trim());
                        } else if let Some(rest) = line.strip_prefix("drm-client-id:") {
                            client_id = Some(rest.trim().to_string());
                        } else if let Some(rest) = line.strip_prefix("drm-engine-") {
                            if let Some((ename, val_s)) = rest.split_once(':') {
                                let ns = val_s
                                    .trim()
                                    .strip_suffix("ns")
                                    .unwrap_or(val_s)
                                    .trim()
                                    .parse::<u64>()
                                    .unwrap_or(0);
                                let canon = canonical_drm_engine(ename.trim());
                                let entry = engs.entry(canon.to_string()).or_insert(0);
                                *entry = (*entry).max(ns);
                            }
                        }
                    }
                    if let Some(pd) = pdev {
                        if pd != igpu_pci {
                            continue;
                        }
                    }
                    let cid = client_id.unwrap_or_else(|| format!("fd-{fd_idx}"));
                    let slot = by_client.entry(cid).or_default();
                    for (eng, ns) in engs {
                        let e = slot.entry(eng).or_insert(0);
                        *e = (*e).max(ns);
                    }
                }
                if by_client.is_empty() {
                    return None;
                }
                let mut totals: BTreeMap<String, u64> = BTreeMap::new();
                for map in by_client.values() {
                    for (eng, &ns) in map {
                        *totals.entry(eng.clone()).or_insert(0) += ns;
                    }
                }
                let comm = read_trimmed(&root.join(format!("proc/{pid}/comm")))
                    .unwrap_or_else(|| format!("pid:{pid}"));
                Some((*pid, comm, totals, by_client.len()))
            })
            .collect();

        let mut seen = BTreeSet::new();
        let mut out = Vec::with_capacity(per_pid.len());
        let mut engine_totals: BTreeMap<String, f64> = BTreeMap::new();
        let mut total_clients = 0usize;

        for (pid, comm, totals, c_count) in per_pid {
            total_clients += c_count;
            let mut pid_render_ns = 0u64;
            let mut pid_render_pct = 0.0;
            for (eng, ns) in totals {
                seen.insert((pid, eng.clone()));
                let pct = match self
                    .prev_drm_engines
                    .insert((pid, eng.clone()), (now_s, ns))
                {
                    Some((pt, pns)) if (now_s - pt) > 0.05 && ns >= pns => {
                        let el_ns = (now_s - pt) * 1e9;
                        ((ns - pns) as f64 / el_ns * 100.0).clamp(0.0, 100.0)
                    }
                    _ => 0.0,
                };
                *engine_totals.entry(eng.clone()).or_insert(0.0) += pct;
                if eng == "Render" {
                    pid_render_ns = ns;
                    pid_render_pct = pct;
                }
            }
            out.push(DrmClientEntry {
                pid,
                comm,
                render_ns: pid_render_ns,
                render_pct: pid_render_pct,
            });
        }
        self.prev_drm_engines.retain(|k, _| seen.contains(k));
        if self.prev_drm_engines.capacity() > 64
            && self.prev_drm_engines.len() * 4 < self.prev_drm_engines.capacity()
        {
            self.prev_drm_engines.shrink_to_fit();
        }
        for v in engine_totals.values_mut() {
            *v = (*v).clamp(0.0, 100.0);
        }
        out.sort_by(|a, b| {
            b.render_pct
                .partial_cmp(&a.render_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.pid.cmp(&b.pid))
        });
        out.truncate(12);
        (out, engine_totals, total_clients)
    }

    fn sample_fans_sensors(&mut self, root: &Path) -> FansSensorsSample {
        let rpms = self.sysfs.read_fan_rpms();
        let (cpu_f, gpu_f, mid_f) = self.sysfs.read_fan_roles();
        for (name, &rpm) in &rpms {
            let entry = self.fan_peaks.entry(name.clone()).or_insert(0);
            if rpm > *entry {
                *entry = rpm;
            }
        }
        let cpu_temp_c = self.sysfs.read_cpu_temp_c();
        let mut nvme_temp_c = None;
        let mut memory_temp_c = None;
        let mut readings = Vec::new();
        if let Ok(rd) = fs::read_dir(root.join("sys/class/hwmon")) {
            let mut dirs: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            dirs.sort();
            for d in dirs {
                // Skip suspended PCI hwmon nodes so reading temp*_input never wakes a D3cold dGPU.
                if let Some(rt) = read_trimmed(&d.join("device/power/runtime_status")) {
                    if rt != "active" {
                        continue;
                    }
                }
                let src = read_trimmed(&d.join("name")).unwrap_or_default();
                let mut indices = Vec::new();
                if let Ok(hd) = fs::read_dir(&d) {
                    for ent in hd.flatten() {
                        let fname = ent.file_name().to_string_lossy().into_owned();
                        if let Some(num) = fname
                            .strip_prefix("temp")
                            .and_then(|s| s.strip_suffix("_input"))
                            .and_then(|s| s.parse::<u32>().ok())
                        {
                            indices.push(num);
                        }
                    }
                }
                indices.sort_unstable();
                for idx in indices {
                    let inp = d.join(format!("temp{idx}_input"));
                    if let Some(mdeg) = read_i64(&inp) {
                        let temp_c = (mdeg as f64) / 1000.0;
                        let label = read_trimmed(&d.join(format!("temp{idx}_label")))
                            .unwrap_or_else(|| format!("{src} temp{idx}"));
                        if src == "nvme" && nvme_temp_c.is_none() {
                            nvme_temp_c = Some(temp_c);
                        } else if (src.contains("spd")
                            || src.contains("jc42")
                            || label.to_ascii_lowercase().contains("dimm"))
                            && memory_temp_c.is_none()
                        {
                            memory_temp_c = Some(temp_c);
                        }
                        readings.push(TempReading {
                            label,
                            temp_c,
                            source: src.clone(),
                        });
                    }
                }
            }
        }
        FansSensorsSample {
            rpms,
            session_peaks: self.fan_peaks.clone(),
            cpu_fan_rpm: cpu_f.map(|x| x.1),
            gpu_fan_rpm: gpu_f.map(|x| x.1),
            mid_fan_rpm: mid_f.map(|x| x.1),
            cpu_temp_c,
            dgpu_temp_c: None,
            nvme_temp_c,
            memory_temp_c,
            readings,
        }
    }

    fn is_whole_disk_name(name: &str) -> bool {
        if name.starts_with("loop")
            || name.starts_with("ram")
            || name.starts_with("dm-")
            || name.starts_with("zram")
        {
            return false;
        }
        if let Some(rest) = name.strip_prefix("nvme") {
            return !rest.contains('p');
        }
        if let Some(rest) = name.strip_prefix("mmcblk") {
            return !rest.contains('p');
        }
        (name.starts_with("sd") || name.starts_with("vd") || name.starts_with("hd"))
            && !name.bytes().last().is_some_and(|b| b.is_ascii_digit())
    }

    fn sample_disks(&mut self, root: &Path, dt: f64) -> Vec<DiskSample> {
        let txt = fs::read_to_string(root.join("proc/diskstats")).unwrap_or_default();
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for line in txt.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 14 {
                continue;
            }
            let name = f[2];
            if !Self::is_whole_disk_name(name) {
                continue;
            }
            let reads_completed = f[3].parse::<u64>().unwrap_or(0);
            let sectors_r = f[5].parse::<u64>().unwrap_or(0);
            let writes_completed = f[7].parse::<u64>().unwrap_or(0);
            let sectors_w = f[9].parse::<u64>().unwrap_or(0);
            let in_flight = f[11].parse::<u64>().unwrap_or(0);
            let io_ms = f[12].parse::<u64>().unwrap_or(0);
            let weighted_io_ms = f[13].parse::<u64>().unwrap_or(0);
            let cur = DiskCounters {
                sectors_r,
                sectors_w,
                reads_completed,
                writes_completed,
                io_ms,
                weighted_io_ms,
            };
            let (read_bps, write_bps, read_iops, write_iops, busy_pct, await_ms) =
                match self.prev_disks.insert(name.into(), cur) {
                    Some(prev) if dt > 0.0 => {
                        let dr_ops = cur.reads_completed.saturating_sub(prev.reads_completed);
                        let dw_ops = cur.writes_completed.saturating_sub(prev.writes_completed);
                        let d_ops = dr_ops.saturating_add(dw_ops);
                        let dw_ms = cur.weighted_io_ms.saturating_sub(prev.weighted_io_ms);
                        let await_v = if d_ops > 0 {
                            Some((dw_ms as f64) / (d_ops as f64))
                        } else {
                            None
                        };
                        (
                            (cur.sectors_r.saturating_sub(prev.sectors_r) as f64) * 512.0 / dt,
                            (cur.sectors_w.saturating_sub(prev.sectors_w) as f64) * 512.0 / dt,
                            (dr_ops as f64) / dt,
                            (dw_ops as f64) / dt,
                            ((cur.io_ms.saturating_sub(prev.io_ms) as f64) / (dt * 1000.0) * 100.0)
                                .clamp(0.0, 100.0),
                            await_v,
                        )
                    }
                    _ => (0.0, 0.0, 0.0, 0.0, 0.0, None),
                };
            seen.insert(name.to_string());
            let bdir = root.join(format!("sys/class/block/{name}"));
            let model = read_trimmed(&bdir.join("device/model"));
            let capacity_bytes = read_i64(&bdir.join("size")).map(|s| (s.max(0) as u64) * 512);
            let rotational = read_i64(&bdir.join("queue/rotational")).map(|r| r != 0);
            let serial = read_trimmed(&bdir.join("device/serial"));
            let wwn = read_trimmed(&bdir.join("wwid"))
                .or_else(|| read_trimmed(&bdir.join("device/wwid")));
            let scheduler = read_trimmed(&bdir.join("queue/scheduler")).and_then(|s| {
                let l = s.find('[')?;
                let r = s.find(']')?;
                (r > l + 1).then(|| s[l + 1..r].to_string())
            });
            let (temp_c, temp_max_c, temp_crit_c) = read_disk_hwmon_temps(&bdir);
            let firmware_rev = read_trimmed(&bdir.join("device/firmware_rev"));
            let nvme_state = read_trimmed(&bdir.join("device/state"));
            let nvme_transport = read_trimmed(&bdir.join("device/transport"));
            let smart = if root == Path::new("/") && name.starts_with("nvme") {
                self.read_nvme_smart_cached(name, dt)
            } else {
                None
            };
            out.push(DiskSample {
                name: name.into(),
                model,
                read_bps,
                write_bps,
                read_iops,
                write_iops,
                await_ms,
                busy_pct,
                queue_depth: in_flight,
                temp_c,
                capacity_bytes,
                rotational,
                total_read_bytes: sectors_r.saturating_mul(512),
                total_written_bytes: sectors_w.saturating_mul(512),
                serial,
                wwn,
                scheduler,
                firmware_rev,
                nvme_state,
                nvme_transport,
                temp_max_c,
                temp_crit_c,
                smart_percentage_used: smart.as_ref().and_then(|s| s.percentage_used),
                smart_available_spare: smart.as_ref().and_then(|s| s.available_spare),
                smart_media_errors: smart.as_ref().and_then(|s| s.media_errors),
                smart_power_on_hours: smart.as_ref().and_then(|s| s.power_on_hours),
            });
        }
        self.prev_disks.retain(|k, _| seen.contains(k));
        self.cached_nvme_smart.retain(|k, _| seen.contains(k));
        if self.prev_disks.capacity() > 64 && self.prev_disks.len() * 4 < self.prev_disks.capacity()
        {
            self.prev_disks.shrink_to_fit();
        }
        if self.cached_nvme_smart.capacity() > 64
            && self.cached_nvme_smart.len() * 4 < self.cached_nvme_smart.capacity()
        {
            self.cached_nvme_smart.shrink_to_fit();
        }
        out
    }

    fn sample_mounts(&self, root: &Path) -> Vec<MountSample> {
        let txt = fs::read_to_string(root.join("proc/mounts")).unwrap_or_default();
        let mut seen_mp = BTreeSet::new();
        let mut out = Vec::new();
        for line in txt.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 3 {
                continue;
            }
            let source = f[0];
            let mount_point = unescape_mount_str(f[1]);
            let fs_type = f[2];
            if !source.starts_with("/dev/")
                || source.starts_with("/dev/loop")
                || matches!(
                    fs_type,
                    "squashfs" | "overlay" | "iso9660" | "tmpfs" | "devtmpfs"
                )
                || mount_point.starts_with("/snap/")
                || !seen_mp.insert(mount_point.clone())
            {
                continue;
            }
            let probe_path = if root == Path::new("/") {
                Path::new(&mount_point).to_path_buf()
            } else {
                root.to_path_buf()
            };
            let (total_bytes, used_bytes, avail_bytes) = match rustix::fs::statvfs(&probe_path) {
                Ok(st) => {
                    let bsize = if st.f_frsize > 0 {
                        st.f_frsize
                    } else {
                        st.f_bsize
                    };
                    let tot = st.f_blocks.saturating_mul(bsize);
                    let avail = st.f_bavail.saturating_mul(bsize);
                    let free = st.f_bfree.saturating_mul(bsize);
                    (tot, tot.saturating_sub(free), avail)
                }
                Err(_) => (0, 0, 0),
            };
            out.push(MountSample {
                source: source.into(),
                mount_point,
                fs_type: fs_type.into(),
                total_bytes,
                used_bytes,
                avail_bytes,
            });
        }
        out
    }

    fn sample_net(&mut self, root: &Path, dt: f64) -> Vec<NetSample> {
        let wireless_txt = fs::read_to_string(root.join("proc/net/wireless")).unwrap_or_default();
        let mut wireless_sig = HashMap::<String, (Option<i32>, Option<u32>)>::new();
        for line in wireless_txt.lines().skip(2) {
            if let Some((iface, rest)) = line.split_once(':') {
                let fields: Vec<&str> = rest.split_whitespace().collect();
                let qual = fields
                    .get(1)
                    .and_then(|s| s.trim_end_matches('.').parse::<f64>().ok())
                    .map(|q| q.round().clamp(0.0, 70.0) as u32);
                let level = fields
                    .get(2)
                    .and_then(|s| s.trim_end_matches('.').parse::<f64>().ok())
                    .map(|l| l.round() as i32);
                wireless_sig.insert(iface.trim().to_string(), (level, qual));
            }
        }
        let dev_txt = fs::read_to_string(root.join("proc/net/dev")).unwrap_or_default();
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for line in dev_txt.lines().skip(2) {
            let Some((raw_iface, rest)) = line.split_once(':') else {
                continue;
            };
            let iface = raw_iface.trim();
            if iface == "lo" {
                continue;
            }
            let nums: Vec<u64> = rest
                .split_whitespace()
                .filter_map(|s| s.parse::<u64>().ok())
                .collect();
            if nums.len() < 10 {
                continue;
            }
            let cur = NetCounters {
                rx_bytes: nums[0],
                tx_bytes: nums[8],
            };
            let (rx_bps, tx_bps) = match self.prev_net.insert(iface.into(), cur) {
                Some(prev) if dt > 0.0 => (
                    (cur.rx_bytes.saturating_sub(prev.rx_bytes) as f64) / dt,
                    (cur.tx_bytes.saturating_sub(prev.tx_bytes) as f64) / dt,
                ),
                _ => (0.0, 0.0),
            };
            seen.insert(iface.to_string());
            let ndir = root.join(format!("sys/class/net/{iface}"));
            let oper = read_trimmed(&ndir.join("operstate")).unwrap_or_default();
            let link_up = oper.eq_ignore_ascii_case("up") || wireless_sig.contains_key(iface);
            let (mut sig, qual) = wireless_sig.get(iface).copied().unwrap_or((None, None));
            let is_wireless = sig.is_some() || ndir.join("wireless").is_dir();
            if is_wireless && link_up && sig.is_none() && root == Path::new("/") {
                sig = iw_link_signal_dbm(iface);
            }
            let (is_virtual, kind) = classify_net_iface(&ndir, iface, is_wireless);
            let speed_mbps = if !is_wireless && !is_virtual && link_up {
                read_i64(&ndir.join("speed"))
                    .filter(|&s| s > 0)
                    .map(|s| s as u32)
            } else {
                None
            };
            out.push(NetSample {
                iface: iface.into(),
                is_wireless,
                is_virtual,
                kind,
                link_up,
                rx_bps,
                tx_bps,
                rx_total_bytes: cur.rx_bytes,
                tx_total_bytes: cur.tx_bytes,
                speed_mbps,
                quality_70: qual,
                signal_dbm: sig,
            });
        }
        // Evict transient interfaces (e.g. veth/docker) that disappeared from /proc/net/dev.
        self.prev_net.retain(|k, _| seen.contains(k));
        if self.prev_net.capacity() > 64 && self.prev_net.len() * 4 < self.prev_net.capacity() {
            self.prev_net.shrink_to_fit();
        }
        out
    }
}

fn canonical_drm_engine(raw: &str) -> &'static str {
    let low = raw.to_ascii_lowercase();
    if low == "render" || low == "rcs" {
        "Render"
    } else if low == "blitter" || low == "copy" || low == "bcs" {
        "Blitter"
    } else if low == "video" || low == "vcs" {
        "Video"
    } else if low == "video-enhance" || low == "vecs" {
        "VideoEnhance"
    } else if low == "compute" || low == "ccs" {
        "Compute"
    } else {
        "Other"
    }
}

fn read_pci_hwmon_temp(pci_dir: &Path) -> Option<f64> {
    let rd = fs::read_dir(pci_dir.join("hwmon")).ok()?;
    for ent in rd.flatten() {
        if let Some(mdeg) = read_i64(&ent.path().join("temp1_input")) {
            return Some((mdeg as f64) / 1000.0);
        }
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NvmeSmartSummary {
    pub percentage_used: Option<u8>,
    pub available_spare: Option<u8>,
    pub media_errors: Option<u64>,
    pub power_on_hours: Option<u64>,
}

pub fn parse_nvme_smart_json(raw: &str) -> Option<NvmeSmartSummary> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let percentage_used = v
        .get("percent_used")
        .or_else(|| v.get("percentage_used"))
        .and_then(|x| x.as_u64())
        .map(|x| x.min(255) as u8);
    let available_spare = v
        .get("avail_spare")
        .or_else(|| v.get("available_spare"))
        .and_then(|x| x.as_u64())
        .map(|x| x.min(100) as u8);
    let media_errors = v.get("media_errors").and_then(|x| x.as_u64());
    let power_on_hours = v.get("power_on_hours").and_then(|x| x.as_u64());
    if percentage_used.is_none()
        && available_spare.is_none()
        && media_errors.is_none()
        && power_on_hours.is_none()
    {
        return None;
    }
    Some(NvmeSmartSummary {
        percentage_used,
        available_spare,
        media_errors,
        power_on_hours,
    })
}

impl TelemetrySampler {
    fn read_nvme_smart_cached(&mut self, name: &str, dt: f64) -> Option<NvmeSmartSummary> {
        let age = self
            .cached_nvme_smart
            .get(name)
            .map(|(rem, _)| *rem - dt)
            .unwrap_or(-1.0);
        if age > 0.0 {
            if let Some((rem, s)) = self.cached_nvme_smart.get_mut(name) {
                *rem = age;
                return Some(s.clone());
            }
        }
        let dev = format!("/dev/{name}");
        let res = std::process::Command::new("nvme")
            .args(["smart-log", &dev, "-o", "json"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        let (summary_opt, ttl) = match res {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                // Avoid repeated failing subprocess spawns when `nvme` is absent or denied.
                (None, 3600.0)
            }
            Ok(o) if o.status.success() => (
                String::from_utf8(o.stdout)
                    .ok()
                    .and_then(|txt| parse_nvme_smart_json(&txt)),
                120.0,
            ),
            Ok(o) if o.status.code() == Some(13) || o.status.code() == Some(1) => (None, 600.0),
            _ => (None, 120.0),
        };
        if let Some(ref summary) = summary_opt {
            self.cached_nvme_smart
                .insert(name.to_string(), (ttl, summary.clone()));
        } else {
            self.cached_nvme_smart
                .insert(name.to_string(), (ttl, NvmeSmartSummary::default()));
        }
        summary_opt.filter(|s| {
            s.percentage_used.is_some()
                || s.available_spare.is_some()
                || s.media_errors.is_some()
                || s.power_on_hours.is_some()
        })
    }
}

fn read_disk_hwmon_temps(block_dir: &Path) -> (Option<f64>, Option<f64>, Option<f64>) {
    for rel in ["device/hwmon", "device/device/hwmon"] {
        if let Ok(rd) = fs::read_dir(block_dir.join(rel)) {
            for ent in rd.flatten() {
                let p = ent.path();
                if let Some(mdeg) = read_i64(&p.join("temp1_input")) {
                    let cur = Some((mdeg as f64) / 1000.0);
                    let max = read_i64(&p.join("temp1_max")).map(|m| (m as f64) / 1000.0);
                    let crit = read_i64(&p.join("temp1_crit")).map(|m| (m as f64) / 1000.0);
                    return (cur, max, crit);
                }
            }
        }
    }
    (None, None, None)
}

fn parse_cpu_list_set(spec: &str) -> BTreeSet<usize> {
    let mut set = BTreeSet::new();
    for part in spec.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            if let (Ok(lo), Ok(hi)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                for i in lo..=hi.min(lo + 1024) {
                    set.insert(i);
                }
            }
        } else if let Ok(v) = p.parse::<usize>() {
            set.insert(v);
        }
    }
    set
}

fn read_policy_groups(root: &Path) -> Vec<CpuPolicyGroup> {
    let base = root.join("sys/devices/system/cpu/cpufreq");
    let Ok(rd) = fs::read_dir(base) else {
        return Vec::new();
    };
    let mut dirs: Vec<std::path::PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("policy"))
        })
        .collect();
    dirs.sort();
    dirs.into_iter()
        .map(|p| CpuPolicyGroup {
            policy: p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            cpus: read_trimmed(&p.join("related_cpus"))
                .or_else(|| read_trimmed(&p.join("affected_cpus")))
                .unwrap_or_default(),
            governor: read_trimmed(&p.join("scaling_governor")),
            epp: read_trimmed(&p.join("energy_performance_preference")),
            min_mhz: read_i64(&p.join("cpuinfo_min_freq")).map(|k| (k / 1000).max(0) as u32),
            max_mhz: read_i64(&p.join("cpuinfo_max_freq")).map(|k| (k / 1000).max(0) as u32),
        })
        .collect()
}

pub fn unescape_mount_str(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

pub fn classify_net_iface(ndir: &Path, iface: &str, is_wireless: bool) -> (bool, String) {
    let low = iface.to_ascii_lowercase();
    if low.starts_with("docker")
        || low.starts_with("br-")
        || low.starts_with("virbr")
        || ndir.join("bridge").is_dir()
    {
        return (true, "bridge".into());
    }
    if low.starts_with("veth") {
        return (true, "veth".into());
    }
    if low.starts_with("tun")
        || low.starts_with("tap")
        || low.starts_with("wg")
        || ndir.join("tun_flags").exists()
    {
        return (true, "vpn".into());
    }
    if !ndir.join("device").exists() {
        return (true, "virtual".into());
    }
    if is_wireless {
        (false, "wifi".into())
    } else {
        (false, "ethernet".into())
    }
}

fn iw_link_signal_dbm(iface: &str) -> Option<i32> {
    let out = std::process::Command::new("iw")
        .args(["dev", iface, "link"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    for line in txt.lines() {
        if let Some(rest) = line.trim().strip_prefix("signal:") {
            if let Some(tok) = rest.split_whitespace().next() {
                if let Ok(dbm) = tok.parse::<i32>() {
                    return Some(dbm);
                }
            }
        }
    }
    None
}

fn parse_size_kb(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if let Some(v) = s.strip_suffix('K').or_else(|| s.strip_suffix('k')) {
        v.parse::<u64>().ok()
    } else if let Some(v) = s.strip_suffix('M').or_else(|| s.strip_suffix('m')) {
        v.parse::<u64>().ok().map(|n| n * 1024)
    } else {
        s.parse::<u64>().ok().map(|b| b / 1024)
    }
}

fn parse_psi(txt: &str) -> (Option<f64>, Option<f64>) {
    let mut some = None;
    let mut full = None;
    for line in txt.lines() {
        for tok in line.split_whitespace() {
            if let Some(val) = tok.strip_prefix("avg10=") {
                let parsed = val.parse::<f64>().ok();
                if line.starts_with("some") {
                    some = parsed;
                } else if line.starts_with("full") {
                    full = parsed;
                }
            }
        }
    }
    (some, full)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FakeWorldMode {
    Normal,
    HighLoad,
    LowBattery,
    DgpuSleeping,
    DgpuActive,
    StressLongNames,
}

#[derive(Debug, Clone)]
pub struct FakeWorld {
    pub mode: FakeWorldMode,
    tick: u64,
}

impl FakeWorld {
    pub fn new(mode: FakeWorldMode) -> Self {
        Self { mode, tick: 0 }
    }

    pub fn static_info(&self) -> StaticSystemInfo {
        let gib = 1024 * 1024 * 1024u64;
        StaticSystemInfo {
            cpu_model: if self.mode == FakeWorldMode::StressLongNames {
                "13th/14th Gen Intel Core i7-14650HX Ultra Long Marketing Name Edition".into()
            } else {
                "Intel(R) Core(TM) i7-14650HX".into()
            },
            cpu_cores_physical: 16,
            cpu_cores_logical: 24,
            cpu_caches: vec![
                CacheLevelInfo {
                    level: 1,
                    kind: "Data".into(),
                    size_kb: 768,
                    count: 16,
                },
                CacheLevelInfo {
                    level: 1,
                    kind: "Instruction".into(),
                    size_kb: 512,
                    count: 16,
                },
                CacheLevelInfo {
                    level: 2,
                    kind: "Unified".into(),
                    size_kb: 20_480,
                    count: 16,
                },
                CacheLevelInfo {
                    level: 3,
                    kind: "Unified".into(),
                    size_kb: 30_720,
                    count: 1,
                },
            ],
            mem_total_bytes: 16 * gib - 420 * 1024 * 1024,
            swap_total_bytes: 8 * gib,
            igpu_name: Some("Intel UHD Graphics (Raptor Lake-S)".into()),
            igpu_driver: Some("i915".into()),
            igpu_pci_addr: Some("0000:00:02.0".into()),
            dgpu_name: Some("NVIDIA GeForce RTX 5050 Laptop GPU".into()),
            dgpu_driver: Some("nvidia".into()),
            dgpu_pci_addr: Some("0000:01:00.0".into()),
            dgpu_vram_total_bytes: Some(8 * gib),
            dgpu_max_gr_mhz: Some(2550),
            hostname: "asus-tuf-f16".into(),
            kernel: "6.8.0-generic".into(),
            os_name: "Ubuntu 24.04 LTS".into(),
        }
    }

    pub fn advance(&mut self, now_s: f64) -> TelemetrySnapshot {
        self.tick = self.tick.saturating_add(1);
        let phase = (now_s * 0.35).sin() * 0.5 + 0.5;
        let (base_cpu, temp_c, rpm_cpu, rpm_gpu) = match self.mode {
            FakeWorldMode::HighLoad => (78.0 + 18.0 * phase, 84.0 + 6.0 * phase, 4800, 5100),
            FakeWorldMode::DgpuActive => (48.0 + 20.0 * phase, 72.0 + 6.0 * phase, 3600, 3900),
            FakeWorldMode::LowBattery => (12.0 + 8.0 * phase, 45.0 + 3.0 * phase, 1800, 0),
            _ => (22.0 + 14.0 * phase, 54.0 + 5.0 * phase, 2400, 2200),
        };
        let mut per_core = Vec::with_capacity(24);
        for c in 0..24 {
            let ripple = ((now_s + c as f64 * 0.25).sin() * 0.5 + 0.5) * 14.0;
            let pct = (base_cpu + ripple - 7.0).clamp(0.0, 100.0);
            per_core.push(CpuCoreTick {
                total_pct: pct,
                user_pct: pct * 0.72,
                sys_pct: pct * 0.23,
                iowait_pct: pct * 0.05,
                mhz: Some(2200.0 + pct * 28.0),
                core_type: Some(if c < 16 { "P".into() } else { "E".into() }),
                core_id: Some(if c < 16 {
                    (c / 2) as u32
                } else {
                    (8 + (c - 16)) as u32
                }),
                temp_c: Some(temp_c - 4.0 + (c % 4) as f64),
            });
        }
        let dgpu_active = matches!(
            self.mode,
            FakeWorldMode::DgpuActive | FakeWorldMode::HighLoad
        );
        let dgpu = if dgpu_active {
            DgpuSample {
                present: true,
                pci_addr: Some("0000:01:00.0".into()),
                runtime_status: Some("active".into()),
                power_state: Some("D0".into()),
                state_label: Some("active".into()),
                active: true,
                name: Some("NVIDIA GeForce RTX 5050 Laptop GPU".into()),
                driver_version: Some("570.124.04".into()),
                util_pct: Some(54.0 + 30.0 * phase),
                mem_util_pct: Some(32.0 + 10.0 * phase),
                enc_util_pct: Some(8.0),
                dec_util_pct: Some(4.0),
                vram_used_bytes: Some(2_400_000_000),
                vram_total_bytes: Some(8_589_934_592),
                gr_mhz: Some(1950),
                mem_mhz: Some(8001),
                max_gr_mhz: Some(2550),
                fan_pct: Some(52),
                pcie_gen: Some(4),
                pcie_width: Some(8),
                pcie_max_gen: Some(4),
                pcie_max_width: Some(8),
                source: Some("nvml".into()),
                temp_c: Some(66.0 + 6.0 * phase),
                power_w: Some(48.0 + 25.0 * phase),
                power_limit_w: Some(100.0),
                pstate: Some(0),
                processes: vec![NvmlProcessEntry {
                    pid: 4210,
                    kind: "G".into(),
                    vram_bytes: Some(1_150_000_000),
                    name: Some("cyberpunk2077".into()),
                }],
            }
        } else {
            DgpuSample {
                present: true,
                pci_addr: Some("0000:01:00.0".into()),
                runtime_status: Some("suspended".into()),
                power_state: Some("D3cold".into()),
                state_label: Some("suspended".into()),
                active: false,
                name: Some("NVIDIA GeForce RTX 5050 Laptop GPU".into()),
                ..Default::default()
            }
        };

        let gib = 1024 * 1024 * 1024u64;
        let total_mem = 16 * gib - 420 * 1024 * 1024;
        let used_mem = ((total_mem as f64) * (0.42 + 0.12 * phase)) as u64;
        let mut rpms = BTreeMap::new();
        rpms.insert("cpu_fan".into(), rpm_cpu);
        rpms.insert("gpu_fan".into(), rpm_gpu);
        let peaks = rpms.clone();

        let (bat_pct, on_ac, bat_status, bat_w) = if self.mode == FakeWorldMode::LowBattery {
            (
                Some(14),
                Some(false),
                Some("Discharging".into()),
                Some(13.2),
            )
        } else {
            (Some(78), Some(true), Some("Not charging".into()), Some(0.0))
        };

        let disk_name = if self.mode == FakeWorldMode::StressLongNames {
            "nvme-WD_PC_SN5000S_SDEQNSJ-512G-1002_Long_Controller"
        } else {
            "nvme0n1"
        };

        TelemetrySnapshot {
            ts: now_s,
            uptime_s: 3600.0 + (self.tick as f64),
            cpu: CpuSample {
                total_pct: base_cpu,
                user_pct: base_cpu * 0.72,
                sys_pct: base_cpu * 0.23,
                iowait_pct: base_cpu * 0.05,
                per_core,
                avg_mhz: Some(2600.0 + 1800.0 * phase),
                governor: Some("powersave".into()),
                epp: Some("balance_performance".into()),
                turbo_enabled: Some(true),
                package_power_w: Some(18.0 + 35.0 * phase),
                temp_c: Some(temp_c),
                load_1: 1.8 + phase,
                load_5: 1.5,
                load_15: 1.2,
                driver: Some("intel_pstate".into()),
                pstate_status: Some("active".into()),
                min_mhz: Some(800.0),
                max_mhz: Some(5200.0),
                runnable_threads: Some(3),
                total_threads: Some(980),
                ctx_switches_s: Some(14_200.0),
                interrupts_s: Some(6_800.0),
                ..Default::default()
            },
            mem: MemSample {
                total_bytes: total_mem,
                available_bytes: total_mem - used_mem,
                used_bytes: used_mem,
                active_anon_bytes: used_mem / 2,
                active_file_bytes: 2 * gib,
                anon_bytes: used_mem / 2,
                file_bytes: 3 * gib,
                shmem_bytes: 256 * 1024 * 1024,
                sreclaimable_bytes: 384 * 1024 * 1024,
                sunreclaim_bytes: 128 * 1024 * 1024,
                buffers_bytes: 256 * 1024 * 1024,
                cached_bytes: 3 * gib,
                slab_bytes: 512 * 1024 * 1024,
                swap_total_bytes: 8 * gib,
                swap_used_bytes: 128 * 1024 * 1024,
                swap_in_pages_s: Some(0.0),
                swap_out_pages_s: Some(if self.mode == FakeWorldMode::HighLoad {
                    45.0
                } else {
                    0.0
                }),
                swap_in_bps: Some(0.0),
                swap_out_bps: Some(if self.mode == FakeWorldMode::HighLoad {
                    45.0 * 4096.0
                } else {
                    0.0
                }),
                psi_some_avg10: Some(if self.mode == FakeWorldMode::HighLoad {
                    2.4
                } else {
                    0.02
                }),
                psi_full_avg10: Some(0.0),
                zram_orig_bytes: Some(256 * 1024 * 1024),
                zram_compr_bytes: Some(64 * 1024 * 1024),
                zram_devices: vec![ZramDeviceSample {
                    name: "zram0".into(),
                    orig_bytes: 256 * 1024 * 1024,
                    compr_bytes: 64 * 1024 * 1024,
                    mem_used_total: 68 * 1024 * 1024,
                }],
                dimm_temp_c: Some(41.0),
                ..Default::default()
            },
            dgpu,
            igpu: IgpuSample {
                present: true,
                name: Some("Intel UHD Graphics (Raptor Lake-S)".into()),
                pci_addr: Some("0000:00:02.0".into()),
                driver: Some("i915".into()),
                act_mhz: Some(450),
                req_mhz: Some(600),
                min_mhz: Some(300),
                max_mhz: Some(1500),
                render_busy_pct: Some(18.0 + 20.0 * phase),
                awake_pct: Some(35.0),
                rc6_pct: Some(65.0),
                temp_c: Some(48.0),
                engines: BTreeMap::from([
                    ("Render".into(), 18.0 + 20.0 * phase),
                    ("Blitter".into(), 3.2),
                    ("Video".into(), 1.5),
                ]),
                client_count: 1,
                clients: vec![DrmClientEntry {
                    pid: 1460,
                    comm: "gnome-shell".into(),
                    render_ns: 1_000_000 * self.tick,
                    render_pct: 6.2,
                }],
                ..Default::default()
            },
            fans: FansSensorsSample {
                rpms,
                session_peaks: peaks,
                cpu_fan_rpm: Some(rpm_cpu),
                gpu_fan_rpm: Some(rpm_gpu),
                mid_fan_rpm: None,
                cpu_temp_c: Some(temp_c),
                dgpu_temp_c: if dgpu_active {
                    Some(66.0 + 6.0 * phase)
                } else {
                    None
                },
                nvme_temp_c: Some(38.0 + 4.0 * phase),
                memory_temp_c: Some(41.0),
                readings: vec![
                    TempReading {
                        label: "Package id 0".into(),
                        temp_c,
                        source: "coretemp".into(),
                    },
                    TempReading {
                        label: "Composite".into(),
                        temp_c: 38.0 + 4.0 * phase,
                        source: "nvme".into(),
                    },
                ],
            },
            disks: vec![DiskSample {
                name: disk_name.into(),
                model: Some("WD PC SN5000S".into()),
                read_bps: 12_000_000.0 * phase,
                write_bps: 4_000_000.0 * phase,
                read_iops: 320.0 * phase,
                write_iops: 90.0 * phase,
                await_ms: Some(0.45),
                busy_pct: 12.0 * phase,
                queue_depth: 1,
                temp_c: Some(38.0 + 4.0 * phase),
                capacity_bytes: Some(512 * gib),
                rotational: Some(false),
                total_read_bytes: 120 * gib,
                total_written_bytes: 45 * gib,
                scheduler: Some("none".into()),
                firmware_rev: Some("731100WD".into()),
                nvme_state: Some("live".into()),
                nvme_transport: Some("pcie".into()),
                temp_max_c: Some(81.8),
                temp_crit_c: Some(84.8),
                ..Default::default()
            }],
            mounts: vec![MountSample {
                source: "/dev/nvme0n1p5".into(),
                mount_point: "/".into(),
                fs_type: "ext4".into(),
                total_bytes: 468 * gib,
                used_bytes: 291 * gib,
                avail_bytes: 153 * gib,
            }],
            net: vec![NetSample {
                iface: "wlp0s20f3".into(),
                is_wireless: true,
                is_virtual: false,
                kind: "wifi".into(),
                link_up: true,
                rx_bps: 250_000.0 * (0.2 + phase),
                tx_bps: 42_000.0 * (0.2 + phase),
                rx_total_bytes: 4_200_000_000,
                tx_total_bytes: 680_000_000,
                quality_70: Some(58),
                signal_dbm: Some(-56),
                ..Default::default()
            }],
            battery: BatterySample {
                present: true,
                on_ac,
                percent: bat_pct,
                status: bat_status,
                power_w: bat_w,
                voltage_v: Some(15.6),
                charge_limit: Some(80),
            },
        }
    }
}

#[cfg(test)]
mod d3cold_guard_tests {
    use super::*;

    #[test]
    fn sample_fans_sensors_skips_suspended_hwmon_nodes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let suspended = root.join("sys/class/hwmon/hwmon0");
        fs::create_dir_all(suspended.join("device/power")).unwrap();
        fs::write(suspended.join("name"), "nouveau\n").unwrap();
        fs::write(suspended.join("temp1_input"), "55000\n").unwrap();
        fs::write(suspended.join("device/power/runtime_status"), "suspended\n").unwrap();

        let active = root.join("sys/class/hwmon/hwmon1");
        fs::create_dir_all(active.join("device/power")).unwrap();
        fs::write(active.join("name"), "nvme\n").unwrap();
        fs::write(active.join("temp1_input"), "41000\n").unwrap();
        fs::write(active.join("device/power/runtime_status"), "active\n").unwrap();

        let mut sampler = TelemetrySampler::with_nvml(
            SysfsBackend::with_root(root),
            Box::new(crate::nvml::NoopNvml),
            None,
        );
        let fans = sampler.sample_fans_sensors(root);
        assert_eq!(fans.nvme_temp_c, Some(41.0));
        assert!(
            fans.readings.iter().all(|r| r.source != "nouveau"),
            "suspended hwmon must not be read: {:?}",
            fans.readings
        );
    }

    #[test]
    fn fake_world_pairs_p_threads_into_physical_cores_and_separates_e_cores() {
        let mut world = FakeWorld::new(FakeWorldMode::Normal);
        let snap = world.advance(1.0);
        assert_eq!(snap.cpu.per_core.len(), 24);
        let mut p_counts = std::collections::BTreeMap::<u32, usize>::new();
        let mut e_counts = std::collections::BTreeMap::<u32, usize>::new();
        for core in &snap.cpu.per_core {
            let cid = core.core_id.expect("fake world core_id must be set");
            match core.core_type.as_deref() {
                Some("P") => *p_counts.entry(cid).or_default() += 1,
                Some("E") => *e_counts.entry(cid).or_default() += 1,
                other => panic!("unexpected core_type: {other:?}"),
            }
        }
        assert_eq!(p_counts.len(), 8);
        assert!(p_counts.values().all(|&n| n == 2));
        assert_eq!(e_counts.len(), 8);
        assert!(e_counts.values().all(|&n| n == 1));
    }
}
