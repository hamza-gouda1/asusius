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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvmlProcessEntry {
    pub pid: u32,
    pub kind: String,
    pub vram_bytes: Option<u64>,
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
    pub pstate: Option<u32>,
    pub enc_util_pct: Option<f64>,
    pub dec_util_pct: Option<f64>,
    pub power_limit_w: Option<f64>,
    pub processes: Vec<NvmlProcessEntry>,
}

pub trait NvmlProvider: Send + Sync {
    fn query_active(&self, pci_addr: &str) -> Option<NvmlSnapshot>;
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
            snap.name = Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned());
        }
    }
    if let Ok(get_drv) = lib.get::<FnDriverVer>(b"nvmlSystemGetDriverVersion\0") {
        let mut buf = [0 as c_char; 80];
        if get_drv(buf.as_mut_ptr(), 80) == NVML_SUCCESS {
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
