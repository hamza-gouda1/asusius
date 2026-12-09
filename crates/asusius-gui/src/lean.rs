// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Process-wide GSK renderer discipline: Cairo by default, or opt-in Intel Vulkan/NGL.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const RENDERER_ENV: &str = "ASUSIUS_RENDERER";
pub const DEFAULT_VULKAN_ICD_DIRS: [&str; 2] = ["/etc/vulkan/icd.d", "/usr/share/vulkan/icd.d"];
pub const DEFAULT_EGL_VENDOR_DIRS: [&str; 2] =
    ["/etc/glvnd/egl_vendor.d", "/usr/share/glvnd/egl_vendor.d"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RendererPlan {
    pub active_label: String,
    pub gsk_renderer: Option<String>,
    pub vk_driver_files: Option<String>,
    pub vk_icd_filenames: Option<String>,
    pub mesa_vk_device_select: Option<String>,
    pub egl_vendor_library_filenames: Option<String>,
}

fn sorted_matching_files(
    dirs: &[&Path],
    prefix: &str,
    contains: &str,
    exclude_substr: Option<&str>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(rd) = fs::read_dir(dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let lower = fname.to_ascii_lowercase();
            if !lower.ends_with(".json") {
                continue;
            }
            if !prefix.is_empty() && !lower.starts_with(prefix) {
                continue;
            }
            if !contains.is_empty() && !lower.contains(contains) {
                continue;
            }
            if let Some(ex) = exclude_substr {
                if lower.contains(ex) {
                    continue;
                }
            }
            let full = path.to_string_lossy().into_owned();
            if seen.insert(full.clone()) {
                out.push(full);
            }
        }
    }
    out
}

pub fn find_intel_vulkan_icds(dirs: &[&Path]) -> Vec<String> {
    sorted_matching_files(dirs, "intel_icd", "", None)
}

pub fn find_mesa_egl_vendors(dirs: &[&Path]) -> Vec<String> {
    sorted_matching_files(dirs, "", "mesa", Some("nvidia"))
}

pub fn find_intel_drm_device_id(drm_root: &Path) -> Option<String> {
    let rd = fs::read_dir(drm_root).ok()?;
    let mut cards: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    cards.sort();
    for card in cards {
        let Some(name) = card.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(suffix) = name.strip_prefix("card") {
            if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
        } else {
            continue;
        }
        let dev_dir = card.join("device");
        let Ok(vendor) = fs::read_to_string(dev_dir.join("vendor")) else {
            continue;
        };
        let Ok(device) = fs::read_to_string(dev_dir.join("device")) else {
            continue;
        };
        if vendor.trim().eq_ignore_ascii_case("0x8086") {
            let trimmed = device.trim().to_ascii_lowercase();
            let dev_hex = trimmed.strip_prefix("0x").unwrap_or(&trimmed);
            if !dev_hex.is_empty() && dev_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(format!("8086:{dev_hex}!"));
            }
        }
    }
    None
}

pub fn resolve_renderer_plan(
    preset_gsk: Option<&str>,
    want_env: Option<&str>,
    drm_root: &Path,
    vulkan_dirs: &[&Path],
    egl_dirs: &[&Path],
) -> RendererPlan {
    if let Some(existing) = preset_gsk.filter(|s| !s.trim().is_empty()) {
        return RendererPlan {
            active_label: existing.to_string(),
            ..Default::default()
        };
    }
    let want = want_env.unwrap_or("cairo").trim().to_ascii_lowercase();
    if want == "intel-vulkan" {
        let icds = find_intel_vulkan_icds(vulkan_dirs);
        if !icds.is_empty() {
            let joined = icds.join(":");
            let mesa_egls = find_mesa_egl_vendors(egl_dirs);
            return RendererPlan {
                active_label: "intel-vulkan".into(),
                gsk_renderer: Some("vulkan".into()),
                vk_driver_files: Some(joined.clone()),
                vk_icd_filenames: Some(joined),
                mesa_vk_device_select: find_intel_drm_device_id(drm_root),
                egl_vendor_library_filenames: (!mesa_egls.is_empty()).then(|| mesa_egls.join(":")),
            };
        }
        return RendererPlan {
            active_label: "cairo".into(),
            gsk_renderer: Some("cairo".into()),
            ..Default::default()
        };
    }
    if want == "intel-ngl" {
        let mesa_egls = find_mesa_egl_vendors(egl_dirs);
        if !mesa_egls.is_empty() {
            return RendererPlan {
                active_label: "intel-ngl".into(),
                gsk_renderer: Some("ngl".into()),
                egl_vendor_library_filenames: Some(mesa_egls.join(":")),
                ..Default::default()
            };
        }
        return RendererPlan {
            active_label: "cairo".into(),
            gsk_renderer: Some("cairo".into()),
            ..Default::default()
        };
    }
    if matches!(want.as_str(), "" | "default") {
        return RendererPlan {
            active_label: "default".into(),
            ..Default::default()
        };
    }
    if matches!(want.as_str(), "gl" | "ngl" | "vulkan") {
        return RendererPlan {
            active_label: want.clone(),
            gsk_renderer: Some(want),
            ..Default::default()
        };
    }
    RendererPlan {
        active_label: "cairo".into(),
        gsk_renderer: Some("cairo".into()),
        ..Default::default()
    }
}

/// Apply renderer environment isolation before `gtk4::init()` opens the display.
pub fn apply_renderer_before_gtk_init() -> String {
    if env::var_os("RAYON_NUM_THREADS").is_none() {
        env::set_var("RAYON_NUM_THREADS", "2");
    }
    let preset = env::var("GSK_RENDERER").ok();
    let want = env::var(RENDERER_ENV).ok();
    let vk_dirs: Vec<&Path> = DEFAULT_VULKAN_ICD_DIRS.iter().map(Path::new).collect();
    let egl_dirs: Vec<&Path> = DEFAULT_EGL_VENDOR_DIRS.iter().map(Path::new).collect();
    let plan = resolve_renderer_plan(
        preset.as_deref(),
        want.as_deref(),
        Path::new("/sys/class/drm"),
        &vk_dirs,
        &egl_dirs,
    );
    if let Some(ref v) = plan.vk_driver_files {
        env::set_var("VK_DRIVER_FILES", v);
    }
    if let Some(ref v) = plan.vk_icd_filenames {
        env::set_var("VK_ICD_FILENAMES", v);
    }
    if let Some(ref v) = plan.mesa_vk_device_select {
        env::set_var("MESA_VK_DEVICE_SELECT", v);
    }
    if let Some(ref v) = plan.egl_vendor_library_filenames {
        env::set_var("__EGL_VENDOR_LIBRARY_FILENAMES", v);
    }
    if let Some(ref r) = plan.gsk_renderer {
        env::set_var("GSK_RENDERER", r);
    }
    plan.active_label
}
