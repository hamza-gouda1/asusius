// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

//! Strictly D3cold-safe NVML dynamic loader (`libnvidia-ml.so.1`).
//! Never initialize or `dlopen` NVML unless PCI `runtime_status == "active"`.

#![allow(unsafe_code)]

use std::ffi::{c_char, c_int, c_uint, c_ulonglong, c_void, CStr, CString};
use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::sysfs::SysfsBackend;

const NVML_SUCCESS: c_int = 0;
const NVML_ERROR_INSUFFICIENT_SIZE: c_int = 7;
const CLOCK_GRAPHICS: c_uint = 0;
const CLOCK_MEM: c_uint = 2;
const NOT_AVAILABLE_ULL: u64 = u64::MAX;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlMemoryV1 {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvmlMemoryV2 {
    version: c_uint,
    total: c_ulonglong,
    reserved: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlProcessInfo {
    pid: c_uint,
    used_gpu_memory: c_ulonglong,
    gpu_instance_id: c_uint,
    compute_instance_id: c_uint,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NvmlProcessEntry {
    pub pid: u32,
    pub kind: String,
    pub vram_bytes: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NvmlSnapshot {
    pub name: Option<String>,
    pub driver_version: Option<String>,
    pub util_pct: Option<f64>,
    pub mem_util_pct: Option<f64>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub temp_c: Option<f64>,
    pub power_w: Option<f64>,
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
    pub throttling_reasons: Option<u64>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub sample_age_s: Option<f64>,
    pub pstate: Option<u32>,
    pub enc_util_pct: Option<f64>,
    pub dec_util_pct: Option<f64>,
    pub power_limit_w: Option<f64>,
    pub processes: Vec<NvmlProcessEntry>,
}

pub trait NvmlProvider: Send + Sync {
    fn query_active(&self, pci_addr: &str) -> Option<NvmlSnapshot>;
    fn shutdown_if_open(&self) {}
}

/// Default dynamic NVML loader. Holds NO library handle until `query_active` is called.
#[derive(Debug, Default)]
pub struct DynamicNvml;

impl NvmlProvider for DynamicNvml {
    fn query_active(&self, pci_addr: &str) -> Option<NvmlSnapshot> {
        query_nvml_lib("libnvidia-ml.so.1", pci_addr)
    }
}

/// No-op NVML provider for GUI processes that must never `dlopen("libnvidia-ml.so.1")`
/// or transitively map `libcuda.so`.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopNvml;

impl NvmlProvider for NoopNvml {
    fn query_active(&self, _pci_addr: &str) -> Option<NvmlSnapshot> {
        None
    }
}

struct OpenNvml {
    lib: libloading::Library,
    shutdown: FnShutdown,
}

impl Drop for OpenNvml {
    fn drop(&mut self) {
        // SAFETY: `shutdown` is resolved from `self.lib` after a successful `nvmlInit_v2`.
        unsafe {
            let _ = (self.shutdown)();
        }
    }
}

/// Persistent NVML session for live GUI ticks when the dGPU is `active`.
/// Lazily opens `libnvidia-ml.so.1` ONLY inside `query_active()` and immediately
/// calls `nvmlShutdown()` + drops the handle on `shutdown_if_open()` or `Drop`.
pub struct NvmlSession {
    lib_name: String,
    open: Mutex<Option<OpenNvml>>,
}

impl Default for NvmlSession {
    fn default() -> Self {
        Self::new()
    }
}

impl NvmlSession {
    pub fn new() -> Self {
        Self::with_lib_name("libnvidia-ml.so.1")
    }

    pub fn with_lib_name(lib_name: impl Into<String>) -> Self {
        Self {
            lib_name: lib_name.into(),
            open: Mutex::new(None),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    pub fn shutdown_if_open(&self) {
        if let Ok(mut guard) = self.open.lock() {
            *guard = None;
        }
    }
}

impl NvmlProvider for NvmlSession {
    fn query_active(&self, pci_addr: &str) -> Option<NvmlSnapshot> {
        let mut guard = self.open.lock().ok()?;
        if guard.is_none() {
            // SAFETY: Called only when PCI runtime_status == "active"; resolves
            // nvmlInit_v2 and nvmlShutdown, keeping the handle only on init success.
            unsafe {
                let lib = libloading::Library::new(&self.lib_name).ok()?;
                let init: FnInitV2 = *lib.get::<FnInitV2>(b"nvmlInit_v2\0").ok()?;
                let shutdown: FnShutdown = *lib.get::<FnShutdown>(b"nvmlShutdown\0").ok()?;
                if init() != NVML_SUCCESS {
                    return None;
                }
                *guard = Some(OpenNvml { lib, shutdown });
            }
        }
        let open = guard.as_ref()?;
        // SAFETY: `open.lib` is initialized and held under the session mutex.
        let snap = unsafe { query_open_nvml(&open.lib, pci_addr) };
        if snap.is_none() {
            *guard = None;
        }
        snap
    }

    fn shutdown_if_open(&self) {
        NvmlSession::shutdown_if_open(self);
    }
}

/// Guarded helper: checks PCI `runtime_status == "active"` BEFORE touching `NvmlProvider`.
pub fn sample_dgpu_if_active(
    pci_dir: &Path,
    pci_addr: &str,
    provider: &dyn NvmlProvider,
) -> (Option<String>, Option<String>, Option<NvmlSnapshot>) {
    let (rt, pstate) = SysfsBackend::runtime_state(pci_dir);
    if rt.as_deref() != Some("active") {
        return (rt, pstate, None);
    }
    let snap = provider.query_active(pci_addr);
    (rt, pstate, snap)
}

type FnInitV2 = unsafe extern "C" fn() -> c_int;
type FnShutdown = unsafe extern "C" fn() -> c_int;
type FnHandleByPci = unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> c_int;
type FnDeviceName = unsafe extern "C" fn(*mut c_void, *mut c_char, c_uint) -> c_int;
type FnDriverVer = unsafe extern "C" fn(*mut c_char, c_uint) -> c_int;
type FnUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> c_int;
type FnMemV1 = unsafe extern "C" fn(*mut c_void, *mut NvmlMemoryV1) -> c_int;
type FnMemV2 = unsafe extern "C" fn(*mut c_void, *mut NvmlMemoryV2) -> c_int;
type FnUintQuery = unsafe extern "C" fn(*mut c_void, *mut c_uint) -> c_int;
type FnClockQuery = unsafe extern "C" fn(*mut c_void, c_uint, *mut c_uint) -> c_int;
type FnTempQuery = unsafe extern "C" fn(*mut c_void, c_uint, *mut c_uint) -> c_int;
type FnPstateQuery = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
type FnCodecUtil = unsafe extern "C" fn(*mut c_void, *mut c_uint, *mut c_uint) -> c_int;
type FnProcs = unsafe extern "C" fn(*mut c_void, *mut c_uint, *mut NvmlProcessInfo) -> c_int;

pub fn query_nvml_lib(lib_name: &str, pci_addr: &str) -> Option<NvmlSnapshot> {
    // SAFETY: Caller has verified runtime_status == "active"; we load the standard
    // read-only NVML shared library, call nvmlInit_v2, query device telemetry, and
    // always invoke nvmlShutdown before unloading.
    unsafe {
        let lib = libloading::Library::new(lib_name).ok()?;
        let init: libloading::Symbol<FnInitV2> = lib.get(b"nvmlInit_v2\0").ok()?;
        let shutdown: libloading::Symbol<FnShutdown> = lib.get(b"nvmlShutdown\0").ok()?;
        if init() != NVML_SUCCESS {
            return None;
        }
        let result = query_open_nvml(&lib, pci_addr);
        let _ = shutdown();
        result
    }
}

unsafe fn query_open_nvml(lib: &libloading::Library, pci_addr: &str) -> Option<NvmlSnapshot> {
    let get_handle: libloading::Symbol<FnHandleByPci> =
        lib.get(b"nvmlDeviceGetHandleByPciBusId_v2\0").ok()?;
    let c_addr = CString::new(pci_addr).ok()?;
    let mut handle: *mut c_void = std::ptr::null_mut();
    if get_handle(c_addr.as_ptr(), &mut handle) != NVML_SUCCESS || handle.is_null() {
        return None;
    }

    let mut snap = NvmlSnapshot::default();
    if let Ok(get_name) = lib.get::<FnDeviceName>(b"nvmlDeviceGetName\0") {
        let mut buf = [0 as c_char; 96];
        if get_name(handle, buf.as_mut_ptr(), 96) == NVML_SUCCESS {
            buf[buf.len() - 1] = 0;
            snap.name = Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned());
        }
    }
    if let Ok(get_drv) = lib.get::<FnDriverVer>(b"nvmlSystemGetDriverVersion\0") {
        let mut buf = [0 as c_char; 80];
        if get_drv(buf.as_mut_ptr(), 80) == NVML_SUCCESS {
            buf[buf.len() - 1] = 0;
            snap.driver_version = Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned());
        }
    }
    if let Ok(get_util) = lib.get::<FnUtil>(b"nvmlDeviceGetUtilizationRates\0") {
        let mut u = NvmlUtilization::default();
        if get_util(handle, &mut u) == NVML_SUCCESS {
            snap.util_pct = Some(u.gpu as f64);
            snap.mem_util_pct = Some(u.memory as f64);
        }
    }
    let mut mem_done = false;
    if let Ok(get_mem2) = lib.get::<FnMemV2>(b"nvmlDeviceGetMemoryInfo_v2\0") {
        let mut m2 = NvmlMemoryV2 {
            version: (std::mem::size_of::<NvmlMemoryV2>() as c_uint) | (2 << 24),
            total: 0,
            reserved: 0,
            free: 0,
            used: 0,
        };
        if get_mem2(handle, &mut m2) == NVML_SUCCESS {
            snap.vram_used_bytes = Some(m2.used);
            snap.vram_total_bytes = Some(m2.total);
            mem_done = true;
        }
    }
    if !mem_done {
        if let Ok(get_mem1) = lib.get::<FnMemV1>(b"nvmlDeviceGetMemoryInfo\0") {
            let mut m1 = NvmlMemoryV1::default();
            if get_mem1(handle, &mut m1) == NVML_SUCCESS {
                snap.vram_used_bytes = Some(m1.used);
                snap.vram_total_bytes = Some(m1.total);
            }
        }
    }
    if let Ok(get_clk) = lib.get::<FnClockQuery>(b"nvmlDeviceGetClockInfo\0") {
        let mut v: c_uint = 0;
        if get_clk(handle, CLOCK_GRAPHICS, &mut v) == NVML_SUCCESS {
            snap.gr_mhz = Some(v);
        }
        if get_clk(handle, CLOCK_MEM, &mut v) == NVML_SUCCESS {
            snap.mem_mhz = Some(v);
        }
    }
    if let Ok(get_max_clk) = lib.get::<FnClockQuery>(b"nvmlDeviceGetMaxClockInfo\0") {
        let mut v: c_uint = 0;
        if get_max_clk(handle, CLOCK_GRAPHICS, &mut v) == NVML_SUCCESS {
            snap.max_gr_mhz = Some(v);
        }
    }
    if let Ok(get_fan) = lib.get::<FnUintQuery>(b"nvmlDeviceGetFanSpeed\0") {
        let mut v: c_uint = 0;
        if get_fan(handle, &mut v) == NVML_SUCCESS {
            snap.fan_pct = Some(v);
        }
    }
    if let Ok(get_pg) = lib.get::<FnUintQuery>(b"nvmlDeviceGetCurrPcieLinkGeneration\0") {
        let mut v: c_uint = 0;
        if get_pg(handle, &mut v) == NVML_SUCCESS {
            snap.pcie_gen = Some(v);
        }
    }
    if let Ok(get_pw) = lib.get::<FnUintQuery>(b"nvmlDeviceGetCurrPcieLinkWidth\0") {
        let mut v: c_uint = 0;
        if get_pw(handle, &mut v) == NVML_SUCCESS {
            snap.pcie_width = Some(v);
        }
    }
    if let Ok(get_mpg) = lib.get::<FnUintQuery>(b"nvmlDeviceGetMaxPcieLinkGeneration\0") {
        let mut v: c_uint = 0;
        if get_mpg(handle, &mut v) == NVML_SUCCESS {
            snap.pcie_max_gen = Some(v);
        }
    }
    if let Ok(get_mpw) = lib.get::<FnUintQuery>(b"nvmlDeviceGetMaxPcieLinkWidth\0") {
        let mut v: c_uint = 0;
        if get_mpw(handle, &mut v) == NVML_SUCCESS {
            snap.pcie_max_width = Some(v);
        }
    }
    snap.source = Some("nvml".into());
    if let Ok(get_temp) = lib.get::<FnTempQuery>(b"nvmlDeviceGetTemperature\0") {
        let mut t: c_uint = 0;
        if get_temp(handle, 0, &mut t) == NVML_SUCCESS {
            snap.temp_c = Some(t as f64);
        }
    }
    if let Ok(get_pow) = lib.get::<FnUintQuery>(b"nvmlDeviceGetPowerUsage\0") {
        let mut mw: c_uint = 0;
        if get_pow(handle, &mut mw) == NVML_SUCCESS {
            snap.power_w = Some((mw as f64) / 1000.0);
        }
    }
    if let Ok(get_lim) = lib.get::<FnUintQuery>(b"nvmlDeviceGetPowerManagementLimit\0") {
        let mut mw: c_uint = 0;
        if get_lim(handle, &mut mw) == NVML_SUCCESS {
            snap.power_limit_w = Some((mw as f64) / 1000.0);
        }
    }
    if let Ok(get_enc) = lib.get::<FnCodecUtil>(b"nvmlDeviceGetEncoderUtilization\0") {
        let mut u: c_uint = 0;
        let mut period: c_uint = 0;
        if get_enc(handle, &mut u, &mut period) == NVML_SUCCESS {
            snap.enc_util_pct = Some(u as f64);
        }
    }
    if let Ok(get_dec) = lib.get::<FnCodecUtil>(b"nvmlDeviceGetDecoderUtilization\0") {
        let mut u: c_uint = 0;
        let mut period: c_uint = 0;
        if get_dec(handle, &mut u, &mut period) == NVML_SUCCESS {
            snap.dec_util_pct = Some(u as f64);
        }
    }
    if let Ok(get_ps) = lib.get::<FnPstateQuery>(b"nvmlDeviceGetPerformanceState\0") {
        let mut ps: c_int = 0;
        if get_ps(handle, &mut ps) == NVML_SUCCESS && (0..32).contains(&ps) {
            snap.pstate = Some(ps as u32);
        }
    }

    let mut by_pid = std::collections::BTreeMap::<u32, NvmlProcessEntry>::new();
    for (sym, kind) in [
        (
            b"nvmlDeviceGetGraphicsRunningProcesses_v3\0".as_slice(),
            "G",
        ),
        (b"nvmlDeviceGetComputeRunningProcesses_v3\0".as_slice(), "C"),
    ] {
        if let Ok(get_procs) = lib.get::<FnProcs>(sym) {
            for entry in read_nvml_procs(&get_procs, handle, kind) {
                by_pid
                    .entry(entry.pid)
                    .and_modify(|cur| {
                        if cur.kind != entry.kind {
                            cur.kind = "C+G".into();
                        }
                        if let Some(v) = entry.vram_bytes {
                            cur.vram_bytes = Some(cur.vram_bytes.unwrap_or(0).max(v));
                        }
                    })
                    .or_insert(entry);
            }
        }
    }
    snap.processes = by_pid.into_values().collect();
    Some(snap)
}

unsafe fn read_nvml_procs(
    fn_ptr: &libloading::Symbol<FnProcs>,
    handle: *mut c_void,
    kind: &str,
) -> Vec<NvmlProcessEntry> {
    let mut cap: usize = 64;
    loop {
        let mut buf = vec![NvmlProcessInfo::default(); cap];
        let mut count: c_uint = cap as c_uint;
        let rc = fn_ptr(handle, &mut count, buf.as_mut_ptr());
        if rc == NVML_SUCCESS {
            let n = (count as usize).min(cap);
            return buf[..n]
                .iter()
                .map(|p| NvmlProcessEntry {
                    pid: p.pid,
                    kind: kind.to_string(),
                    vram_bytes: if p.used_gpu_memory == NOT_AVAILABLE_ULL {
                        None
                    } else {
                        Some(p.used_gpu_memory)
                    },
                    name: std::fs::read_to_string(format!("/proc/{}/comm", p.pid))
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                })
                .collect();
        }
        if rc == NVML_ERROR_INSUFFICIENT_SIZE && cap < 4096 {
            cap = (count as usize).max(cap * 2).min(4096);
            continue;
        }
        return Vec::new();
    }
}

pub const DGPU_IDLE_SAMPLES: u32 = 3;
pub const DGPU_IDLE_BACKOFF_S: f64 = 30.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DgpuStateOutput {
    pub state_label: String,
    pub runtime_status: Option<String>,
    pub power_state: Option<String>,
    pub active: bool,
    pub snapshot: Option<NvmlSnapshot>,
}

/// D3cold-safe dGPU state machine (`idle-released`, `lost`, `unsupported`, cached static fields)
/// matching `f532e93:telemetry/gpu_nvidia.py`.
pub struct DgpuStateMachine {
    session: NvmlSession,
    smi_fallback: NvidiaSmiFallbackProvider,
    allow_real_probes: bool,
    use_in_process_nvml: bool,
    idle_streak: u32,
    idle_released_until: f64,
    cached_name: Option<String>,
    cached_driver: Option<String>,
    cached_vram_total: Option<u64>,
    cached_max_gr_mhz: Option<u32>,
}

impl Default for DgpuStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl DgpuStateMachine {
    pub fn new() -> Self {
        Self::with_probes(true)
    }

    pub fn with_probes(allow_real_probes: bool) -> Self {
        Self {
            session: NvmlSession::new(),
            smi_fallback: NvidiaSmiFallbackProvider::default(),
            allow_real_probes,
            use_in_process_nvml: true,
            idle_streak: 0,
            idle_released_until: 0.0,
            cached_name: None,
            cached_driver: None,
            cached_vram_total: None,
            cached_max_gr_mhz: None,
        }
    }

    /// Create an FD-free state machine for long-lived daemons: never `dlopen`s
    /// `libnvidia-ml.so.1` or holds `/dev/nvidia*` descriptors, delegating active-only
    /// reads to short-lived `nvidia-smi` child processes so `D3cold` is never blocked.
    pub fn new_fd_free(allow_real_probes: bool) -> Self {
        Self {
            use_in_process_nvml: false,
            ..Self::with_probes(allow_real_probes)
        }
    }

    pub fn is_session_open(&self) -> bool {
        self.session.is_open()
    }

    pub fn shutdown_if_open(&self) {
        self.session.shutdown_if_open();
    }

    pub fn sample(&mut self, pci_dir: &Path, pci_addr: &str, now_s: f64) -> DgpuStateOutput {
        let (rt, pstate) = SysfsBackend::runtime_state(pci_dir);
        match rt.as_deref() {
            Some("suspended") => {
                self.idle_streak = 0;
                self.idle_released_until = 0.0;
                self.session.shutdown_if_open();
                return DgpuStateOutput {
                    state_label: "suspended".into(),
                    runtime_status: rt,
                    power_state: pstate,
                    active: false,
                    snapshot: self.cached_shell_snapshot(),
                };
            }
            Some("error") => {
                self.idle_streak = 0;
                self.session.shutdown_if_open();
                return DgpuStateOutput {
                    state_label: "lost".into(),
                    runtime_status: rt,
                    power_state: pstate,
                    active: false,
                    snapshot: self.cached_shell_snapshot(),
                };
            }
            Some("unsupported") => {
                self.idle_streak = 0;
                self.session.shutdown_if_open();
                return DgpuStateOutput {
                    state_label: "unsupported".into(),
                    runtime_status: rt,
                    power_state: pstate,
                    active: false,
                    snapshot: self.cached_shell_snapshot(),
                };
            }
            Some("active") => {}
            _ => {
                self.session.shutdown_if_open();
                return DgpuStateOutput {
                    state_label: rt.clone().unwrap_or_else(|| "unknown".into()),
                    runtime_status: rt,
                    power_state: pstate,
                    active: false,
                    snapshot: self.cached_shell_snapshot(),
                };
            }
        }

        if now_s < self.idle_released_until {
            self.session.shutdown_if_open();
            let mut snap = self.cached_shell_snapshot().unwrap_or_default();
            snap.source = Some("idle-released".into());
            return DgpuStateOutput {
                state_label: "idle-released".into(),
                runtime_status: rt,
                power_state: pstate,
                active: true,
                snapshot: Some(snap),
            };
        }

        if !self.allow_real_probes {
            return DgpuStateOutput {
                state_label: "active".into(),
                runtime_status: rt,
                power_state: pstate,
                active: true,
                snapshot: self.cached_shell_snapshot(),
            };
        }

        let snap = if self.use_in_process_nvml {
            self.session
                .query_active(pci_addr)
                .or_else(|| self.smi_fallback.query_active(pci_addr))
        } else {
            self.smi_fallback.query_active(pci_addr)
        };

        if let Some(mut s) = snap {
            if let Some(ref n) = s.name {
                self.cached_name = Some(n.clone());
            } else {
                s.name = self.cached_name.clone();
            }
            if let Some(ref d) = s.driver_version {
                self.cached_driver = Some(d.clone());
            } else {
                s.driver_version = self.cached_driver.clone();
            }
            if let Some(vt) = s.vram_total_bytes {
                self.cached_vram_total = Some(vt);
            } else {
                s.vram_total_bytes = self.cached_vram_total;
            }
            if let Some(mg) = s.max_gr_mhz {
                self.cached_max_gr_mhz = Some(mg);
            } else {
                s.max_gr_mhz = self.cached_max_gr_mhz;
            }

            let is_idle = s.processes.is_empty() && s.util_pct.unwrap_or(0.0) < 1.0;
            if is_idle {
                self.idle_streak = self.idle_streak.saturating_add(1);
                if self.idle_streak >= DGPU_IDLE_SAMPLES {
                    self.idle_streak = 0;
                    self.idle_released_until = now_s + DGPU_IDLE_BACKOFF_S;
                    self.session.shutdown_if_open();
                    s.source = Some("idle-released".into());
                    return DgpuStateOutput {
                        state_label: "idle-released".into(),
                        runtime_status: rt,
                        power_state: pstate,
                        active: true,
                        snapshot: Some(s),
                    };
                }
            } else {
                self.idle_streak = 0;
            }
            DgpuStateOutput {
                state_label: "active".into(),
                runtime_status: rt,
                power_state: pstate,
                active: true,
                snapshot: Some(s),
            }
        } else {
            self.session.shutdown_if_open();
            DgpuStateOutput {
                state_label: "active".into(),
                runtime_status: rt,
                power_state: pstate,
                active: true,
                snapshot: self.cached_shell_snapshot(),
            }
        }
    }

    fn cached_shell_snapshot(&self) -> Option<NvmlSnapshot> {
        if self.cached_name.is_none()
            && self.cached_driver.is_none()
            && self.cached_vram_total.is_none()
            && self.cached_max_gr_mhz.is_none()
        {
            return None;
        }
        Some(NvmlSnapshot {
            name: self.cached_name.clone(),
            driver_version: self.cached_driver.clone(),
            vram_total_bytes: self.cached_vram_total,
            max_gr_mhz: self.cached_max_gr_mhz,
            source: Some("cached".into()),
            ..Default::default()
        })
    }
}

fn run_cmd_with_timeout(
    program: &str,
    args: &[&str],
    timeout: std::time::Duration,
) -> Option<std::process::Output> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = cmd.spawn().ok()?;
    let pgid = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw);

    let stdout_pipe = child.stdout.take();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = stdout_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });

    let kill_and_reap = |child: &mut std::process::Child| {
        if let Some(pg) = pgid {
            let _ = rustix::process::kill_process_group(pg, rustix::process::Signal::KILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    };

    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    kill_and_reap(&mut child);
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => {
                kill_and_reap(&mut child);
                break None;
            }
        }
    };

    let stdout = out_thread.join().unwrap_or_default();
    status.map(|st| std::process::Output {
        status: st,
        stdout,
        stderr: Vec::new(),
    })
}

fn pci_runtime_is_active(sysfs_root: &Path, pci_addr: &str) -> Option<bool> {
    let dev_dir = sysfs_root.join("sys/bus/pci/devices").join(pci_addr);
    let rt_path = dev_dir.join("power/runtime_status");
    match std::fs::read_to_string(&rt_path) {
        Ok(s) => Some(s.trim() == "active"),
        Err(_) if dev_dir.exists() => Some(false),
        Err(_) => None,
    }
}

/// Rate-limited `nvidia-smi` fallback provider (never `dlopen`s `libnvidia-ml.so.1`).
pub struct NvidiaSmiFallbackProvider {
    smi_bin: String,
    sysfs_root: std::path::PathBuf,
    timeout: std::time::Duration,
    min_interval_s: f64,
    last_call: Mutex<Option<(std::time::Instant, Option<NvmlSnapshot>)>>,
}

impl Default for NvidiaSmiFallbackProvider {
    fn default() -> Self {
        Self {
            smi_bin: "nvidia-smi".into(),
            sysfs_root: std::path::PathBuf::from("/"),
            timeout: std::time::Duration::from_millis(1500),
            min_interval_s: 2.0,
            last_call: Mutex::new(None),
        }
    }
}

impl NvidiaSmiFallbackProvider {
    pub fn with_config(
        smi_bin: impl Into<String>,
        sysfs_root: impl Into<std::path::PathBuf>,
        timeout: std::time::Duration,
        min_interval_s: f64,
    ) -> Self {
        Self {
            smi_bin: smi_bin.into(),
            sysfs_root: sysfs_root.into(),
            timeout,
            min_interval_s,
            last_call: Mutex::new(None),
        }
    }
}

pub fn parse_nvidia_smi_csv(csv_line: &str) -> Option<NvmlSnapshot> {
    let cols: Vec<&str> = csv_line.trim().split(',').map(str::trim).collect();
    if cols.len() < 11 {
        return None;
    }
    let fopt = |idx: usize| -> Option<f64> {
        let s = cols.get(idx)?.trim();
        if s.is_empty() || s.contains("N/A") || s.contains("Not Supported") {
            None
        } else {
            s.parse::<f64>().ok().filter(|v| v.is_finite())
        }
    };
    let uopt = |idx: usize| -> Option<u32> { fopt(idx).map(|v| v.round().max(0.0) as u32) };
    let sopt = |idx: usize| -> Option<String> {
        let s = cols.get(idx)?.trim();
        if s.is_empty() || s.contains("N/A") {
            None
        } else {
            Some(s.to_string())
        }
    };
    let pstate = cols
        .get(10)
        .and_then(|s| s.trim().strip_prefix('P'))
        .and_then(|n| n.parse::<u32>().ok());
    Some(NvmlSnapshot {
        name: sopt(0),
        driver_version: sopt(1),
        util_pct: fopt(2),
        mem_util_pct: fopt(3),
        vram_used_bytes: fopt(4).map(|mib| (mib * 1024.0 * 1024.0).round() as u64),
        vram_total_bytes: fopt(5).map(|mib| (mib * 1024.0 * 1024.0).round() as u64),
        temp_c: fopt(6),
        power_w: fopt(7),
        power_limit_w: fopt(8),
        gr_mhz: uopt(9),
        pstate,
        mem_mhz: uopt(11),
        max_gr_mhz: uopt(12),
        fan_pct: uopt(13),
        pcie_gen: uopt(14),
        pcie_width: uopt(15),
        source: Some("nvidia-smi".into()),
        ..Default::default()
    })
}

impl NvmlProvider for NvidiaSmiFallbackProvider {
    fn query_active(&self, pci_addr: &str) -> Option<NvmlSnapshot> {
        if pci_runtime_is_active(&self.sysfs_root, pci_addr) != Some(true) {
            if let Ok(mut guard) = self.last_call.lock() {
                *guard = None;
            }
            return None;
        }
        let now = std::time::Instant::now();
        if let Ok(guard) = self.last_call.lock() {
            if let Some((prev_t, ref cached)) = *guard {
                let age = now.duration_since(prev_t).as_secs_f64();
                if age < self.min_interval_s {
                    let mut c = cached.clone();
                    if let Some(ref mut s) = c {
                        s.sample_age_s = Some(age);
                    }
                    return c;
                }
            }
        }
        let out = run_cmd_with_timeout(
            &self.smi_bin,
            &[
                "-i",
                pci_addr,
                "--query-gpu=name,driver_version,utilization.gpu,utilization.memory,memory.used,memory.total,temperature.gpu,power.draw,power.limit,clocks.current.graphics,pstate,clocks.current.memory,clocks.max.graphics,fan.speed,pcie.link.gen.current,pcie.link.width.current",
                "--format=csv,noheader,nounits",
            ],
            self.timeout,
        );
        let mut snap = out
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.lines().next().and_then(parse_nvidia_smi_csv));
        if let Some(ref mut s) = snap {
            s.sample_age_s = Some(0.0);
            if pci_runtime_is_active(&self.sysfs_root, pci_addr) != Some(false) {
                if let Some(po) = run_cmd_with_timeout(
                    &self.smi_bin,
                    &[
                        "-i",
                        pci_addr,
                        "--query-compute-apps=pid,process_name,used_gpu_memory",
                        "--format=csv,noheader,nounits",
                    ],
                    self.timeout,
                ) {
                    if po.status.success() {
                        if let Ok(txt) = String::from_utf8(po.stdout) {
                            for line in txt.lines() {
                                let cols: Vec<&str> = line.split(',').map(str::trim).collect();
                                if cols.len() >= 3 {
                                    if let Ok(pid) = cols[0].parse::<u32>() {
                                        let vram = cols[2]
                                            .parse::<f64>()
                                            .ok()
                                            .map(|m| (m * 1024.0 * 1024.0).round() as u64);
                                        s.processes.push(NvmlProcessEntry {
                                            pid,
                                            kind: "C".into(),
                                            vram_bytes: vram,
                                            name: Some(cols[1].to_string())
                                                .filter(|n| !n.is_empty()),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Ok(mut guard) = self.last_call.lock() {
            *guard = Some((std::time::Instant::now(), snap.clone()));
        }
        snap
    }
}

struct IpcProbeConfig {
    sock_path: std::path::PathBuf,
    allow_smi_fallback: bool,
    smi_fallback: NvidiaSmiFallbackProvider,
}

impl IpcProbeConfig {
    fn query_daemon_sync(&self) -> std::result::Result<Option<NvmlSnapshot>, ()> {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        if !self.sock_path.exists() {
            return Err(());
        }
        let mut stream = UnixStream::connect(&self.sock_path).map_err(|_| ())?;
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(350)));
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(350)));
        let req = asusius_core::ipc::IpcRequest {
            v: asusius_core::ipc::IPC_VERSION,
            id: "gui-dgpu".into(),
            op: asusius_core::ipc::IpcOp::DgpuSample,
            params: serde_json::json!({}),
        };
        let line = serde_json::to_string(&req).map_err(|_| ())?;
        stream.write_all(line.as_bytes()).map_err(|_| ())?;
        stream.write_all(b"\n").map_err(|_| ())?;
        stream.flush().map_err(|_| ())?;
        let mut first = String::new();
        BufReader::new(stream)
            .read_line(&mut first)
            .map_err(|_| ())?;
        let resp: asusius_core::ipc::IpcResponse = serde_json::from_str(&first).map_err(|_| ())?;
        if !resp.ok {
            return Err(());
        }
        let data = resp.data.ok_or(())?;
        let out: DgpuStateOutput = serde_json::from_value(data).map_err(|_| ())?;
        Ok(out.snapshot.map(|mut s| {
            if s.sample_age_s.is_none() {
                s.sample_age_s = Some(0.0);
            }
            s
        }))
    }
}

#[derive(Default)]
struct DeviceWorkerState {
    in_flight: bool,
    worker_spawns: usize,
    last_snap: Option<(std::time::Instant, Option<NvmlSnapshot>)>,
}

/// Safe IPC NVML proxy for `asusius-gui`: queries `asusiusd` (`IpcOp::DgpuSample`) on a bounded
/// per-device worker thread so `asusius-gui` NEVER loads `libnvidia-ml.so.1` and slow probes or
/// rate-limited `nvidia-smi` fallbacks never block caller threads.
pub struct IpcNvmlProvider {
    cfg: std::sync::Arc<IpcProbeConfig>,
    workers: std::sync::Arc<(
        Mutex<std::collections::HashMap<String, DeviceWorkerState>>,
        std::sync::Condvar,
    )>,
}

impl IpcNvmlProvider {
    pub fn new(sock_path: std::path::PathBuf, allow_smi_fallback: bool) -> Self {
        Self::with_smi_fallback(
            sock_path,
            allow_smi_fallback,
            NvidiaSmiFallbackProvider::default(),
        )
    }

    pub fn with_smi_fallback(
        sock_path: std::path::PathBuf,
        allow_smi_fallback: bool,
        smi_fallback: NvidiaSmiFallbackProvider,
    ) -> Self {
        Self {
            cfg: std::sync::Arc::new(IpcProbeConfig {
                sock_path,
                allow_smi_fallback,
                smi_fallback,
            }),
            workers: std::sync::Arc::new((
                Mutex::new(std::collections::HashMap::new()),
                std::sync::Condvar::new(),
            )),
        }
    }

    pub fn worker_spawn_count(&self, pci_addr: &str) -> usize {
        self.workers
            .0
            .lock()
            .ok()
            .and_then(|g| g.get(pci_addr).map(|w| w.worker_spawns))
            .unwrap_or(0)
    }
}

impl NvmlProvider for IpcNvmlProvider {
    fn query_active(&self, pci_addr: &str) -> Option<NvmlSnapshot> {
        const REFRESH_MIN_INTERVAL_S: f64 = 0.75;
        const WORKER_WAIT_CAP: std::time::Duration = std::time::Duration::from_millis(120);

        let (lock, cvar) = &*self.workers;
        let mut guard = lock.lock().ok()?;
        let now = std::time::Instant::now();
        let need_spawn = {
            let entry = guard.entry(pci_addr.to_string()).or_default();
            let cache_stale = match entry.last_snap {
                Some((ts, _)) => now.duration_since(ts).as_secs_f64() >= REFRESH_MIN_INTERVAL_S,
                None => true,
            };
            if !entry.in_flight && cache_stale {
                entry.in_flight = true;
                entry.worker_spawns = entry.worker_spawns.saturating_add(1);
                true
            } else {
                false
            }
        };

        if need_spawn {
            let cfg = std::sync::Arc::clone(&self.cfg);
            let workers = std::sync::Arc::clone(&self.workers);
            let addr = pci_addr.to_string();
            let spawn_res = std::thread::Builder::new()
                .name("asusius-gpu-probe".into())
                .spawn(move || {
                    let res = match cfg.query_daemon_sync() {
                        Ok(snap) => snap,
                        Err(()) => {
                            if cfg.allow_smi_fallback {
                                cfg.smi_fallback.query_active(&addr)
                            } else {
                                None
                            }
                        }
                    };
                    let (wlock, wcvar) = &*workers;
                    if let Ok(mut wguard) = wlock.lock() {
                        let st = wguard.entry(addr).or_default();
                        st.last_snap = Some((std::time::Instant::now(), res));
                        st.in_flight = false;
                        wcvar.notify_all();
                    }
                });
            if spawn_res.is_err() {
                if let Some(st) = guard.get_mut(pci_addr) {
                    st.in_flight = false;
                }
                cvar.notify_all();
                return None;
            }
        }

        let deadline = std::time::Instant::now() + WORKER_WAIT_CAP;
        while guard.get(pci_addr).is_some_and(|st| st.in_flight) {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            let Ok((next_guard, res)) = cvar.wait_timeout(guard, rem) else {
                return None;
            };
            guard = next_guard;
            if res.timed_out() {
                break;
            }
        }

        guard.get(pci_addr).and_then(|st| {
            let (ts, ref snap) = st.last_snap.as_ref()?;
            let mut cloned = snap.clone()?;
            cloned.sample_age_s = Some(std::time::Instant::now().duration_since(*ts).as_secs_f64());
            Some(cloned)
        })
    }
}
