// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::Path;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::nvml::{NvmlProcessEntry, NvmlProvider, NvmlSession, NvmlSnapshot};
use crate::procs::ProcEntry;
use crate::sysfs::{read_i64, read_trimmed, SysfsBackend};

pub const MEM_HISTORY_CAP: usize = 360;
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
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MemSample {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub active_anon_bytes: u64,
    pub active_file_bytes: u64,
    pub buffers_bytes: u64,
    pub cached_bytes: u64,
    pub slab_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_in_pages_s: Option<f64>,
    pub swap_out_pages_s: Option<f64>,
    pub psi_some_avg10: Option<f64>,
    pub psi_full_avg10: Option<f64>,
    pub zram_orig_bytes: Option<u64>,
    pub zram_compr_bytes: Option<u64>,
    pub zswap_stored_bytes: Option<u64>,
    pub zswap_pool_bytes: Option<u64>,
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
    pub pci_addr: Option<String>,
    pub driver: Option<String>,
    pub act_mhz: Option<u32>,
    pub req_mhz: Option<u32>,
    pub min_mhz: Option<u32>,
    pub max_mhz: Option<u32>,
    pub render_busy_pct: Option<f64>,
    pub awake_pct: Option<f64>,
    pub temp_c: Option<f64>,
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
    pub busy_pct: f64,
    pub queue_depth: u64,
    pub temp_c: Option<f64>,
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
    pub link_up: bool,
    pub rx_bps: f64,
    pub tx_bps: f64,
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
            let size_bytes: u64 = members.iter().map(|p| p.rss_bytes).sum();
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
    io_ms: u64,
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
    prev_rapl: Option<(f64, u64)>,
    prev_vmstat: Option<(f64, u64, u64)>,
    prev_disks: HashMap<String, DiskCounters>,
    prev_net: HashMap<String, NetCounters>,
    prev_rc6_ms: Option<(f64, u64)>,
    prev_drm_render: HashMap<u32, (f64, u64)>,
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
            prev_rapl: None,
            prev_vmstat: None,
            prev_disks: HashMap::new(),
            prev_net: HashMap::new(),
            prev_rc6_ms: None,
            prev_drm_render: HashMap::new(),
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
        let igpu = devs.iter().find(|d| {
            d.vendor.eq_ignore_ascii_case("0x8086") || d.vendor.eq_ignore_ascii_case("0x1002")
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

        StaticSystemInfo {
            cpu_model,
            cpu_cores_physical: physical,
            cpu_cores_logical: logical,
            cpu_caches,
            mem_total_bytes: mem_total,
            swap_total_bytes: swap_total,
            igpu_name: igpu.map(|d| format!("{} GPU", d.driver.as_deref().unwrap_or("Integrated"))),
            igpu_driver: igpu.and_then(|d| d.driver.clone()),
            igpu_pci_addr: igpu.map(|d| d.addr.clone()),
            dgpu_name: dgpu.map(|d| format!("NVIDIA Discrete GPU ({})", d.addr)),
            dgpu_driver: dgpu.and_then(|d| d.driver.clone()),
            dgpu_pci_addr: dgpu.map(|d| d.addr.clone()),
            dgpu_vram_total_bytes: None,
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
        let cpu = self.sample_cpu(&root, now_s, dt, want_policy, fans.cpu_temp_c);
        let mem = self.sample_mem(&root, now_s, dt, want_vmstat);
        let dgpu = self.sample_dgpu();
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
        let base = self.sysfs.root().join("sys/devices/system/cpu/cpu0/cache");
        let Ok(rd) = fs::read_dir(base) else {
            return Vec::new();
        };
        let mut by_key = BTreeMap::<(u32, String), CacheLevelInfo>::new();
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
    ) -> CpuSample {
        let stat_txt = fs::read_to_string(root.join("proc/stat")).unwrap_or_default();
        let mut cur_tot = None;
        let mut cur_cores = Vec::new();
        for line in stat_txt.lines() {
            if line.starts_with("cpu ") {
                cur_tot = Self::parse_stat_line(line);
            } else if let Some(after) = line.strip_prefix("cpu") {
                if after.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                    if let Some(c) = Self::parse_stat_line(line) {
                        cur_cores.push(c);
                    }
                }
            }
        }
        let (total_pct, user_pct, sys_pct, iowait_pct) = match (cur_tot, self.prev_cpu_total) {
            (Some(cur), Some(prev)) => cur.delta_pct(prev),
            _ => (0.0, 0.0, 0.0, 0.0),
        };
        if let Some(c) = cur_tot {
            self.prev_cpu_total = Some(c);
        }

        let mut per_core = Vec::with_capacity(cur_cores.len());
        let mut mhz_sum = 0.0;
        let mut mhz_n = 0usize;
        for (idx, cur) in cur_cores.iter().enumerate() {
            let (t, u, s, w) = self
                .prev_cpu_cores
                .get(idx)
                .map(|&prev| cur.delta_pct(prev))
                .unwrap_or((0.0, 0.0, 0.0, 0.0));
            let mhz = read_i64(&root.join(format!(
                "sys/devices/system/cpu/cpu{idx}/cpufreq/scaling_cur_freq"
            )))
            .map(|khz| (khz as f64) / 1000.0);
            if let Some(m) = mhz {
                mhz_sum += m;
                mhz_n += 1;
            }
            per_core.push(CpuCoreTick {
                total_pct: t,
                user_pct: u,
                sys_pct: s,
                iowait_pct: w,
                mhz,
            });
        }
        self.prev_cpu_cores = cur_cores;
        let avg_mhz = if mhz_n > 0 {
            Some(mhz_sum / (mhz_n as f64))
        } else {
            None
        };

        let (load_1, load_5, load_15) = read_trimmed(&root.join("proc/loadavg"))
            .map(|s| {
                let mut it = s.split_whitespace().filter_map(|x| x.parse::<f64>().ok());
                (
                    it.next().unwrap_or(0.0),
                    it.next().unwrap_or(0.0),
                    it.next().unwrap_or(0.0),
                )
            })
            .unwrap_or((0.0, 0.0, 0.0));

        let governor = if want_policy {
            read_trimmed(&root.join("sys/devices/system/cpu/cpufreq/policy0/scaling_governor"))
        } else {
            None
        };
        let epp = if want_policy {
            self.sysfs.get_cpu_epp()
        } else {
            None
        };
        let turbo_enabled = if want_policy {
            self.sysfs.get_turbo_boost()
        } else {
            None
        };

        let rapl_path = root.join("sys/class/powercap/intel-rapl:0/energy_uj");
        let package_power_w = read_i64(&rapl_path).and_then(|uj| {
            let u = uj.max(0) as u64;
            let prev = self.prev_rapl.replace((now_s, u));
            if let Some((pt, pu)) = prev {
                let el = now_s - pt;
                if el > 0.05 && u >= pu {
                    return Some(((u - pu) as f64) / (el * 1_000_000.0));
                }
            }
            None
        });

        CpuSample {
            total_pct,
            user_pct,
            sys_pct,
            iowait_pct,
            per_core,
            avg_mhz,
            governor,
            epp,
            turbo_enabled,
            package_power_w,
            temp_c,
            load_1,
            load_5,
            load_15,
        }
    }

    fn sample_mem(&mut self, root: &Path, now_s: f64, _dt: f64, want_vmstat: bool) -> MemSample {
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

        let (zram_orig_bytes, zram_compr_bytes) =
            read_trimmed(&root.join("sys/block/zram0/mm_stat"))
                .map(|s| {
                    let mut nums = s.split_whitespace().filter_map(|t| t.parse::<u64>().ok());
                    (nums.next(), nums.next())
                })
                .unwrap_or((None, None));
        let zswap_stored_bytes = read_i64(&root.join("sys/kernel/debug/zswap/stored_pages"))
            .map(|p| (p.max(0) as u64) * 4096);
        let zswap_pool_bytes =
            read_i64(&root.join("sys/kernel/debug/zswap/pool_total_size")).map(|b| b.max(0) as u64);

        MemSample {
            total_bytes: total,
            available_bytes: avail,
            used_bytes: total.saturating_sub(avail),
            active_anon_bytes: get("Active(anon)"),
            active_file_bytes: get("Active(file)"),
            buffers_bytes: get("Buffers"),
            cached_bytes: get("Cached"),
            slab_bytes: get("Slab"),
            swap_total_bytes: swap_total,
            swap_used_bytes: swap_total.saturating_sub(swap_free),
            swap_in_pages_s,
            swap_out_pages_s,
            psi_some_avg10: psi_some,
            psi_full_avg10: psi_full,
            zram_orig_bytes,
            zram_compr_bytes,
            zswap_stored_bytes,
            zswap_pool_bytes,
        }
    }

    fn sample_dgpu(&mut self) -> DgpuSample {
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
        let (rt, pstate) = SysfsBackend::runtime_state(&dev.dir);
        let active = rt.as_deref() == Some("active");
        if !active {
            if let Some(cb) = &self.nvml_session_shutdown_cb {
                cb();
            }
            return DgpuSample {
                present: true,
                pci_addr: Some(dev.addr),
                runtime_status: rt,
                power_state: pstate,
                active: false,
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
                active: true,
                name: s.name,
                driver_version: s.driver_version,
                util_pct: s.util_pct,
                mem_util_pct: s.mem_util_pct,
                enc_util_pct: s.enc_util_pct,
                dec_util_pct: s.dec_util_pct,
                vram_used_bytes: s.vram_used_bytes,
                vram_total_bytes: s.vram_total_bytes,
                gr_mhz: s.gr_mhz,
                mem_mhz: s.mem_mhz,
                temp_c: s.temp_c,
                power_w: s.power_w,
                power_limit_w: s.power_limit_w,
                pstate: s.pstate,
                processes: s.processes,
            },
            None => DgpuSample {
                present: true,
                pci_addr: Some(dev.addr),
                runtime_status: rt,
                power_state: pstate,
                active: true,
                ..Default::default()
            },
        }
    }

    fn sample_igpu(&mut self, root: &Path, now_s: f64, _dt: f64) -> IgpuSample {
        let Some(dev) = self.sysfs.display_devices().into_iter().find(|d| {
            d.vendor.eq_ignore_ascii_case("0x8086") || d.vendor.eq_ignore_ascii_case("0x1002")
        }) else {
            return IgpuSample::default();
        };
        let drm_dir = dev.dir.join("drm");
        let card_dir = fs::read_dir(&drm_dir).ok().and_then(|rd| {
            rd.flatten().map(|e| e.path()).find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("card"))
            })
        });

        let (act_mhz, req_mhz, min_mhz, max_mhz, awake_pct) = if let Some(ref cdir) = card_dir {
            let act = read_i64(&cdir.join("gt_act_freq_mhz")).map(|v| v as u32);
            let req = read_i64(&cdir.join("gt_cur_freq_mhz")).map(|v| v as u32);
            let min = read_i64(&cdir.join("gt_min_freq_mhz")).map(|v| v as u32);
            let max = read_i64(&cdir.join("gt_max_freq_mhz")).map(|v| v as u32);
            let awake = read_i64(&cdir.join("gt/gt0/rc6_residency_ms")).and_then(|ms| {
                let u = ms.max(0) as u64;
                let prev = self.prev_rc6_ms.replace((now_s, u));
                if let Some((pt, pms)) = prev {
                    let el_ms = (now_s - pt) * 1000.0;
                    if el_ms > 50.0 && u >= pms {
                        let rc6_pct = ((u - pms) as f64 / el_ms * 100.0).clamp(0.0, 100.0);
                        return Some((100.0 - rc6_pct).clamp(0.0, 100.0));
                    }
                }
                None
            });
            (act, req, min, max, awake)
        } else {
            (None, None, None, None, None)
        };

        let clients = self.sample_drm_fdinfo(root, now_s);
        let render_busy_pct = if clients.is_empty() {
            None
        } else {
            Some(
                clients
                    .iter()
                    .map(|c| c.render_pct)
                    .sum::<f64>()
                    .clamp(0.0, 100.0),
            )
        };

        IgpuSample {
            present: true,
            pci_addr: Some(dev.addr),
            driver: dev.driver,
            act_mhz,
            req_mhz,
            min_mhz,
            max_mhz,
            render_busy_pct,
            awake_pct,
            temp_c: None,
            clients,
        }
    }

    fn sample_drm_fdinfo(&mut self, root: &Path, now_s: f64) -> Vec<DrmClientEntry> {
        let Ok(rd) = fs::read_dir(root.join("proc")) else {
            return Vec::new();
        };
        let pids: Vec<u32> = rd
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .collect();
        let raw_clients: Vec<(u32, String, u64)> = pids
            .into_par_iter()
            .filter_map(|pid| {
                let fdinfo_dir = root.join(format!("proc/{pid}/fdinfo"));
                let rd = fs::read_dir(fdinfo_dir).ok()?;
                let mut total_render_ns = 0u64;
                let mut found = false;
                for ent in rd.flatten() {
                    let Ok(txt) = fs::read_to_string(ent.path()) else {
                        continue;
                    };
                    if !txt.contains("drm-driver:") {
                        continue;
                    }
                    found = true;
                    for line in txt.lines() {
                        if let Some(rest) = line.strip_prefix("drm-engine-render:") {
                            let val = rest
                                .trim()
                                .strip_suffix("ns")
                                .unwrap_or(rest)
                                .trim()
                                .parse::<u64>()
                                .unwrap_or(0);
                            total_render_ns = total_render_ns.saturating_add(val);
                        }
                    }
                }
                if !found {
                    return None;
                }
                let comm = read_trimmed(&root.join(format!("proc/{pid}/comm")))
                    .unwrap_or_else(|| format!("pid:{pid}"));
                Some((pid, comm, total_render_ns))
            })
            .collect();

        let mut seen = BTreeSet::new();
        let mut out = Vec::with_capacity(raw_clients.len());
        for (pid, comm, render_ns) in raw_clients {
            seen.insert(pid);
            let pct = match self.prev_drm_render.insert(pid, (now_s, render_ns)) {
                Some((pt, pns)) if (now_s - pt) > 0.05 && render_ns >= pns => {
                    let el_ns = (now_s - pt) * 1e9;
                    ((render_ns - pns) as f64 / el_ns * 100.0).clamp(0.0, 100.0)
                }
                _ => 0.0,
            };
            out.push(DrmClientEntry {
                pid,
                comm,
                render_ns,
                render_pct: pct,
            });
        }
        self.prev_drm_render.retain(|pid, _| seen.contains(pid));
        out.sort_by(|a, b| {
            b.render_pct
                .partial_cmp(&a.render_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.pid.cmp(&b.pid))
        });
        out.truncate(12);
        out
    }

    fn sample_fans_sensors(&mut self, root: &Path) -> FansSensorsSample {
        let rpms = self.sysfs.read_fan_rpms();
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
                let src = read_trimmed(&d.join("name")).unwrap_or_default();
                for idx in 1..=8 {
                    let inp = d.join(format!("temp{idx}_input"));
                    if let Some(mdeg) = read_i64(&inp) {
                        let temp_c = (mdeg as f64) / 1000.0;
                        let label = read_trimmed(&d.join(format!("temp{idx}_label")))
                            .unwrap_or_else(|| format!("{src} temp{idx}"));
                        if src == "nvme" && nvme_temp_c.is_none() {
                            nvme_temp_c = Some(temp_c);
                        } else if (src.contains("spd")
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
            let sectors_r = f[5].parse::<u64>().unwrap_or(0);
            let sectors_w = f[9].parse::<u64>().unwrap_or(0);
            let in_flight = f[11].parse::<u64>().unwrap_or(0);
            let io_ms = f[12].parse::<u64>().unwrap_or(0);
            let cur = DiskCounters {
                sectors_r,
                sectors_w,
                io_ms,
            };
            let (read_bps, write_bps, busy_pct) = match self.prev_disks.insert(name.into(), cur) {
                Some(prev) if dt > 0.0 => (
                    (cur.sectors_r.saturating_sub(prev.sectors_r) as f64) * 512.0 / dt,
                    (cur.sectors_w.saturating_sub(prev.sectors_w) as f64) * 512.0 / dt,
                    ((cur.io_ms.saturating_sub(prev.io_ms) as f64) / (dt * 1000.0) * 100.0)
                        .clamp(0.0, 100.0),
                ),
                _ => (0.0, 0.0, 0.0),
            };
            seen.insert(name.to_string());
            let model = read_trimmed(&root.join(format!("sys/class/block/{name}/device/model")));
            out.push(DiskSample {
                name: name.into(),
                model,
                read_bps,
                write_bps,
                busy_pct,
                queue_depth: in_flight,
                temp_c: None,
            });
        }
        self.prev_disks.retain(|k, _| seen.contains(k));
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
            let mount_point = f[1];
            let fs_type = f[2];
            if !source.starts_with("/dev/") || !seen_mp.insert(mount_point.to_string()) {
                continue;
            }
            let probe_path = if root == Path::new("/") {
                Path::new(mount_point).to_path_buf()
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
                mount_point: mount_point.into(),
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
        let mut wireless_sig = HashMap::<String, i32>::new();
        for line in wireless_txt.lines().skip(2) {
            if let Some((iface, rest)) = line.split_once(':') {
                let fields: Vec<&str> = rest.split_whitespace().collect();
                if let Some(level) = fields
                    .get(2)
                    .and_then(|s| s.trim_end_matches('.').parse::<f64>().ok())
                {
                    wireless_sig.insert(iface.trim().to_string(), level.round() as i32);
                }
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
            let oper = read_trimmed(&root.join(format!("sys/class/net/{iface}/operstate")))
                .unwrap_or_default();
            let link_up = oper.eq_ignore_ascii_case("up") || wireless_sig.contains_key(iface);
            let sig = wireless_sig.get(iface).copied();
            let is_wireless = sig.is_some()
                || root
                    .join(format!("sys/class/net/{iface}/wireless"))
                    .is_dir();
            out.push(NetSample {
                iface: iface.into(),
                is_wireless,
                link_up,
                rx_bps,
                tx_bps,
                signal_dbm: sig,
            });
        }
        // Evict transient interfaces (e.g. veth/docker) that disappeared from /proc/net/dev.
        self.prev_net.retain(|k, _| seen.contains(k));
        out
    }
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
                temp_c: Some(66.0 + 6.0 * phase),
                power_w: Some(48.0 + 25.0 * phase),
                power_limit_w: Some(100.0),
                pstate: Some(0),
                processes: vec![NvmlProcessEntry {
                    pid: 4210,
                    kind: "G".into(),
                    vram_bytes: Some(1_150_000_000),
                }],
            }
        } else {
            DgpuSample {
                present: true,
                pci_addr: Some("0000:01:00.0".into()),
                runtime_status: Some("suspended".into()),
                power_state: Some("D3cold".into()),
                active: false,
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
            },
            mem: MemSample {
                total_bytes: total_mem,
                available_bytes: total_mem - used_mem,
                used_bytes: used_mem,
                active_anon_bytes: used_mem / 2,
                active_file_bytes: 2 * gib,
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
                psi_some_avg10: Some(if self.mode == FakeWorldMode::HighLoad {
                    2.4
                } else {
                    0.02
                }),
                psi_full_avg10: Some(0.0),
                zram_orig_bytes: Some(256 * 1024 * 1024),
                zram_compr_bytes: Some(64 * 1024 * 1024),
                zswap_stored_bytes: None,
                zswap_pool_bytes: None,
            },
            dgpu,
            igpu: IgpuSample {
                present: true,
                pci_addr: Some("0000:00:02.0".into()),
                driver: Some("i915".into()),
                act_mhz: Some(450),
                req_mhz: Some(600),
                min_mhz: Some(300),
                max_mhz: Some(1500),
                render_busy_pct: Some(18.0 + 20.0 * phase),
                awake_pct: Some(35.0),
                temp_c: Some(48.0),
                clients: vec![DrmClientEntry {
                    pid: 1460,
                    comm: "gnome-shell".into(),
                    render_ns: 1_000_000 * self.tick,
                    render_pct: 6.2,
                }],
            },
            fans: FansSensorsSample {
                rpms,
                session_peaks: peaks,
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
                busy_pct: 12.0 * phase,
                queue_depth: 1,
                temp_c: Some(38.0 + 4.0 * phase),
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
                link_up: true,
                rx_bps: 250_000.0 * (0.2 + phase),
                tx_bps: 42_000.0 * (0.2 + phase),
                signal_dbm: Some(-56),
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
