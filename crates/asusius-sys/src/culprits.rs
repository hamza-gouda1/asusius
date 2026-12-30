// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use asusius_core::sanitize::clean;
use serde::{Deserialize, Serialize};

use crate::nvml::{sample_dgpu_if_active, DynamicNvml, NvmlProvider, NvmlSnapshot};
use crate::procs::app_from_cgroup;
use crate::sysfs::SysfsBackend;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WakeCulprit {
    pub pid: u32,
    pub name: String,
    pub cmdline: String,
    pub app_id: Option<String>,
    pub vram_bytes: Option<u64>,
    pub nvml_kind: Option<String>,
    pub held_devices: Vec<String>,
    pub estimated_penalty_w: f64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DgpuCulpritReport {
    pub present: bool,
    pub pci_addr: Option<String>,
    pub runtime_status: Option<String>,
    pub power_state: Option<String>,
    pub dgpu_active: bool,
    pub on_ac: Option<bool>,
    pub power_w: Option<f64>,
    pub culprits: Vec<WakeCulprit>,
    pub note: String,
}

/// Inspect why the NVIDIA discrete GPU is awake without EVER waking a sleeping GPU.
pub fn detect_dgpu_culprits(sysfs: &SysfsBackend) -> DgpuCulpritReport {
    detect_dgpu_culprits_with(sysfs, &DynamicNvml)
}

/// Detect dGPU wake culprits without mapping `libnvidia-ml.so.1` into the caller.
/// Skips `nvidia-smi` when running against a fake sysfs root or `ASUSIUS_FAKE_WORLD`.
pub fn detect_dgpu_culprits_fd_free(sysfs: &SysfsBackend) -> DgpuCulpritReport {
    if sysfs.is_fake() || std::env::var_os("ASUSIUS_FAKE_WORLD").is_some() {
        return detect_dgpu_culprits_with(sysfs, &crate::nvml::NoopNvml);
    }
    let prov = crate::nvml::NvidiaSmiFallbackProvider::with_config(
        "nvidia-smi",
        sysfs.root(),
        std::time::Duration::from_millis(1500),
        2.0,
    );
    detect_dgpu_culprits_with(sysfs, &prov)
}

pub fn detect_dgpu_culprits_with(
    sysfs: &SysfsBackend,
    nvml: &dyn NvmlProvider,
) -> DgpuCulpritReport {
    let nvidia_dev = sysfs
        .display_devices()
        .into_iter()
        .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"));
    let Some(dev) = nvidia_dev else {
        return DgpuCulpritReport {
            present: false,
            pci_addr: None,
            runtime_status: None,
            power_state: None,
            dgpu_active: false,
            on_ac: sysfs.on_ac(),
            power_w: None,
            culprits: Vec::new(),
            note: "No NVIDIA discrete GPU found on PCI bus.".into(),
        };
    };

    let (rt, ps, nvml_snap) = sample_dgpu_if_active(&dev.dir, &dev.addr, nvml);
    if rt.as_deref() != Some("active") {
        let state_label = match rt.as_deref() {
            Some("suspended") => "Sleeping (D3cold) — zero wakeups triggered.",
            Some("error") => "Driver error state — monitoring paused.",
            _ => "Not active — NVML and /proc/*/fd skipped.",
        };
        return DgpuCulpritReport {
            present: true,
            pci_addr: Some(dev.addr),
            runtime_status: rt,
            power_state: ps,
            dgpu_active: false,
            on_ac: sysfs.on_ac(),
            power_w: None,
            culprits: Vec::new(),
            note: state_label.into(),
        };
    }

    let drm_nodes = nvidia_drm_nodes(sysfs.root(), &dev.addr);
    let culprits =
        correlate_active_culprits(sysfs.root(), &dev.addr, &drm_nodes, nvml_snap.as_ref());
    let power_w = nvml_snap.as_ref().and_then(|s| s.power_w);
    let note = if culprits.is_empty() {
        "dGPU is active, but no accessible process holds /dev/nvidia* or NVML context (may be owned by another UID such as display manager or root).".into()
    } else {
        format!(
            "Found {} process(es) holding NVIDIA GPU awake.",
            culprits.len()
        )
    };

    DgpuCulpritReport {
        present: true,
        pci_addr: Some(dev.addr),
        runtime_status: rt,
        power_state: ps,
        dgpu_active: true,
        on_ac: sysfs.on_ac(),
        power_w,
        culprits,
        note,
    }
}

fn nvidia_drm_nodes(root: &Path, pci_addr: &str) -> BTreeSet<String> {
    let mut nodes = BTreeSet::new();
    let drm_dir = root.join("sys/bus/pci/devices").join(pci_addr).join("drm");
    if let Ok(rd) = fs::read_dir(drm_dir) {
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with("card") || name.starts_with("renderD") {
                    nodes.insert(format!("/dev/dri/{name}"));
                }
            }
        }
    }
    nodes
}

fn correlate_active_culprits(
    root: &Path,
    pci_addr: &str,
    drm_nodes: &BTreeSet<String>,
    nvml_snap: Option<&NvmlSnapshot>,
) -> Vec<WakeCulprit> {
    let mut proc_map: BTreeMap<u32, WakeCulprit> = BTreeMap::new();
    let total_power_w = nvml_snap.and_then(|s| s.power_w).unwrap_or(8.5);

    if let Some(snap) = nvml_snap {
        for p in &snap.processes {
            proc_map.insert(
                p.pid,
                WakeCulprit {
                    pid: p.pid,
                    name: String::new(),
                    cmdline: String::new(),
                    app_id: None,
                    vram_bytes: p.vram_bytes,
                    nvml_kind: Some(p.kind.clone()),
                    held_devices: Vec::new(),
                    estimated_penalty_w: 0.0,
                    reason: format!("Active NVML {} context", p.kind),
                },
            );
        }
    }

    let proc_dir = root.join("proc");
    if let Ok(rd) = fs::read_dir(&proc_dir) {
        for entry in rd.flatten() {
            let Some(pid_str) = entry.file_name().to_str().map(ToOwned::to_owned) else {
                continue;
            };
            if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            let pdir = entry.path();
            let held = scan_proc_gpu_fds(&pdir, pci_addr, drm_nodes);
            if held.is_empty() && !proc_map.contains_key(&pid) {
                continue;
            }
            let culprit = proc_map.entry(pid).or_insert_with(|| WakeCulprit {
                pid,
                name: String::new(),
                cmdline: String::new(),
                app_id: None,
                vram_bytes: None,
                nvml_kind: None,
                held_devices: Vec::new(),
                estimated_penalty_w: 0.0,
                reason: "Holds GPU device file descriptor (blocks D3cold)".into(),
            });
            for h in held {
                if !culprit.held_devices.contains(&h) {
                    culprit.held_devices.push(h);
                }
            }
            if !culprit.held_devices.is_empty() && culprit.nvml_kind.is_some() {
                culprit.reason = format!(
                    "Active NVML {} context + open {}",
                    culprit.nvml_kind.as_deref().unwrap_or("GPU"),
                    culprit.held_devices.join(", ")
                );
            }
        }
    }

    let count = proc_map.len().max(1) as f64;
    let per_proc_w = ((total_power_w / count) * 10.0).round() / 10.0;
    let mut out: Vec<WakeCulprit> = proc_map
        .into_values()
        .map(|mut c| {
            let pdir = proc_dir.join(c.pid.to_string());
            c.name = read_proc_comm(&pdir).unwrap_or_else(|| format!("pid {}", c.pid));
            c.cmdline = read_proc_cmdline(&pdir).unwrap_or_else(|| c.name.clone());
            c.app_id = fs::read_to_string(pdir.join("cgroup"))
                .ok()
                .and_then(|cg| app_from_cgroup(&cg).0);
            c.estimated_penalty_w = per_proc_w;
            c
        })
        .collect();

    out.sort_by(|a, b| {
        b.vram_bytes
            .unwrap_or(0)
            .cmp(&a.vram_bytes.unwrap_or(0))
            .then_with(|| b.held_devices.len().cmp(&a.held_devices.len()))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    out
}

fn scan_proc_gpu_fds(pdir: &Path, pci_addr: &str, drm_nodes: &BTreeSet<String>) -> Vec<String> {
    let mut held = Vec::new();
    let fd_dir = pdir.join("fd");
    let Ok(rd) = fs::read_dir(&fd_dir) else {
        return held;
    };
    for fd_entry in rd.flatten() {
        let Ok(target) = fs::read_link(fd_entry.path()) else {
            continue;
        };
        let t_str = target.to_string_lossy();
        let clean_target = t_str.trim_end_matches(" (deleted)");
        if clean_target.starts_with("/dev/nvidia") || drm_nodes.contains(clean_target) {
            let label = clean(clean_target, 64);
            if !held.contains(&label) {
                held.push(label);
            }
        } else if clean_target.starts_with("/dev/dri/") {
            if let Some(fd_name) = fd_entry.file_name().to_str() {
                if let Ok(fdinfo) = fs::read_to_string(pdir.join("fdinfo").join(fd_name)) {
                    if fdinfo
                        .lines()
                        .any(|l| l.starts_with("drm-pdev:") && l.contains(pci_addr))
                    {
                        let label = clean(clean_target, 64);
                        if !held.contains(&label) {
                            held.push(label);
                        }
                    }
                }
            }
        }
    }
    held
}

fn read_proc_comm(pdir: &Path) -> Option<String> {
    fs::read_to_string(pdir.join("comm"))
        .ok()
        .map(|s| clean(&s, 64))
        .filter(|s| !s.is_empty())
}

fn read_proc_cmdline(pdir: &Path) -> Option<String> {
    let bytes = fs::read(pdir.join("cmdline")).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let parts: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|seg| !seg.is_empty())
        .map(|seg| String::from_utf8_lossy(seg).into_owned())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(clean(&parts.join(" "), 160))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fd_free_culprits_skips_nvidia_smi_on_fake_active_dgpu() {
        let dir = tempfile::tempdir().unwrap();
        let dev = dir.path().join("sys/bus/pci/devices/0000:01:00.0");
        fs::create_dir_all(dev.join("power")).unwrap();
        fs::write(dev.join("vendor"), "0x10de\n").unwrap();
        fs::write(dev.join("class"), "0x030000\n").unwrap();
        fs::write(dev.join("power/runtime_status"), "active\n").unwrap();

        let sysfs = SysfsBackend::with_root(dir.path());
        assert!(sysfs.is_fake());
        let rep = detect_dgpu_culprits_fd_free(&sysfs);
        assert!(rep.present);
        assert!(rep.dgpu_active);
        assert_eq!(rep.power_w, None);
    }
}
