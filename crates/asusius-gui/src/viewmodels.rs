// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Display-free viewmodels: formatters, fan curve presets/editing, keyboard effects,
//! treemap/sunburst disk geometry, WCAG ink picking, and the 21-page navigation registry.

use asusius_core::models::{aura_mode_name, FanPoint, KbdEffect, TUF_DEVICE_TYPE};
use asusius_sys::culprits::DgpuCulpritReport;

use crate::palette::wcag_contrast_ratio;

// -- Navigation Registry (exact 21 pages matching Python window.py) --

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavSection {
    Overview,
    Monitor,
    Laptop,
    Automation,
    System,
}

pub fn nav_section_heading(section: NavSection) -> Option<&'static str> {
    match section {
        NavSection::Overview => None,
        NavSection::Monitor => Some("MONITOR"),
        NavSection::Laptop => Some("LAPTOP"),
        NavSection::Automation => Some("AUTOMATION"),
        NavSection::System => Some("SYSTEM"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavEntry {
    pub key: &'static str,
    pub title: &'static str,
    pub icon_name: &'static str,
    pub section: NavSection,
    pub keywords: &'static str,
    pub parkable: bool,
    pub sample_hz: u8,
}

pub const NAV_ENTRIES: [NavEntry; 21] = [
    NavEntry {
        key: "dashboard",
        title: "Dashboard",
        icon_name: "view-grid-symbolic",
        section: NavSection::Overview,
        keywords: "dashboard overview summary home",
        parkable: false,
        sample_hz: 1,
    },
    NavEntry {
        key: "updates",
        title: "Updates",
        icon_name: "software-update-available-symbolic",
        section: NavSection::Overview,
        keywords: "apt snap flatpak firmware cve changelog",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "processes",
        title: "Processes",
        icon_name: "view-list-bullet-symbolic",
        section: NavSection::Monitor,
        keywords: "apps tasks top kill priority",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "cpu",
        title: "Processor",
        icon_name: "asusius-cpu-symbolic",
        section: NavSection::Monitor,
        keywords: "cpu processor cores frequency rapl governor",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "memory",
        title: "Memory",
        icon_name: "asusius-memory-symbolic",
        section: NavSection::Monitor,
        keywords: "ram swap zram zswap psi",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "dgpu",
        title: "NVIDIA",
        icon_name: "asusius-dgpu-symbolic",
        section: NavSection::Monitor,
        keywords: "nvidia rtx dgpu graphics vram d3cold",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "igpu",
        title: "Intel",
        icon_name: "asusius-igpu-symbolic",
        section: NavSection::Monitor,
        keywords: "intel amd igpu graphics rc6 fdinfo drm",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "fanmon",
        title: "Fans & temperatures",
        icon_name: "asusius-fan-symbolic",
        section: NavSection::Monitor,
        keywords: "rpm thermal hwmon sensors temp",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "storage",
        title: "Storage",
        icon_name: "drive-harddisk-solidstate-symbolic",
        section: NavSection::Monitor,
        keywords: "disk nvme mount analyzer treemap",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "network",
        title: "Network",
        icon_name: "network-transmit-receive-symbolic",
        section: NavSection::Monitor,
        keywords: "wifi ethernet rx tx signal",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "performance",
        title: "Performance",
        icon_name: "power-profile-performance-symbolic",
        section: NavSection::Laptop,
        keywords: "profile quiet balanced preset limits ppt game mode",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "fans",
        title: "Fan curves",
        icon_name: "asusius-fan-curve-symbolic",
        section: NavSection::Laptop,
        keywords: "fan curve cpu gpu pwm",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "gpu",
        title: "GPU mode",
        icon_name: "asusius-gpu-mode-symbolic",
        section: NavSection::Laptop,
        keywords: "hybrid integrated mux cardwire sysfs culprits",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "display",
        title: "Display",
        icon_name: "preferences-desktop-display-symbolic",
        section: NavSection::Laptop,
        keywords: "refresh rate hz overdrive vrr mutter",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "battery",
        title: "Battery",
        icon_name: "battery-level-80-symbolic",
        section: NavSection::Laptop,
        keywords: "charge limit wear cycle upower history analytics",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "keyboard",
        title: "Keyboard",
        icon_name: "input-keyboard-symbolic",
        section: NavSection::Laptop,
        keywords: "rgb aura backlight brightness effects",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "gestures",
        title: "Touchpad & gestures",
        icon_name: "input-touchpad-symbolic",
        section: NavSection::Laptop,
        keywords: "touchpad swipe pinch quick settings",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "automation",
        title: "Rules",
        icon_name: "media-playlist-repeat-symbolic",
        section: NavSection::Automation,
        keywords: "automation rules triggers actions daemon",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "agent",
        title: "Agent access",
        icon_name: "channel-secure-symbolic",
        section: NavSection::Automation,
        keywords: "mcp claude permissions approvals audit",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "services",
        title: "Services",
        icon_name: "system-run-symbolic",
        section: NavSection::System,
        keywords: "systemd daemon unit service",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "about",
        title: "About",
        icon_name: "help-about-symbolic",
        section: NavSection::System,
        keywords: "diagnostics hardware quirks version license",
        parkable: true,
        sample_hz: 1,
    },
];

pub fn find_nav_entry(key: &str) -> Option<&'static NavEntry> {
    NAV_ENTRIES.iter().find(|e| e.key == key)
}

pub fn gpu_vendor_title(name: Option<&str>, fallback: &str) -> String {
    let n = name.unwrap_or("").to_ascii_lowercase();
    if n.contains("nvidia") {
        "NVIDIA graphics".into()
    } else if n.contains("amd") || n.contains("radeon") {
        "AMD graphics".into()
    } else if n.contains("intel") {
        "Intel graphics".into()
    } else {
        fallback.into()
    }
}

pub fn gpu_sidebar_label(name: Option<&str>, fallback: &str) -> String {
    let n = name.unwrap_or("").to_ascii_lowercase();
    if n.contains("nvidia") {
        "NVIDIA".into()
    } else if n.contains("amd") || n.contains("radeon") {
        "AMD".into()
    } else if n.contains("intel") {
        "Intel".into()
    } else {
        fallback.into()
    }
}

pub fn profile_display_info(raw: Option<&str>) -> (&'static str, &'static str) {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("quiet") | Some("low-power") | Some("power-saver") => {
            ("Quiet", "power-profile-power-saver-symbolic")
        }
        Some("balanced") => ("Balanced", "power-profile-balanced-symbolic"),
        Some("performance") => ("Performance", "power-profile-performance-symbolic"),
        _ => ("Profile", "power-profile-balanced-symbolic"),
    }
}

pub fn human_gov(gov: &str) -> &str {
    match gov {
        "powersave" => "Dynamic",
        "performance" => "Max fixed",
        "schedutil" => "Schedutil",
        "ondemand" => "On-demand",
        "conservative" => "Conservative",
        other => other,
    }
}

pub fn human_epp(epp: &str) -> &str {
    match epp {
        "power" => "Battery",
        "balance_power" => "Efficiency",
        "balance_performance" => "Balanced",
        "performance" => "Max boost",
        other => other,
    }
}

pub fn battery_icon_name(pct: Option<u8>, status: Option<&str>) -> &'static str {
    let charging = status
        .map(|s| s.eq_ignore_ascii_case("charging"))
        .unwrap_or(false);
    let full = status
        .map(|s| s.eq_ignore_ascii_case("full") || s.eq_ignore_ascii_case("fully-charged"))
        .unwrap_or(false);
    if full && pct.is_none_or(|p| p >= 95) {
        return "battery-full-charged-symbolic";
    }
    let level = pct.unwrap_or(50);
    if charging {
        if level >= 90 {
            "battery-level-100-charging-symbolic"
        } else if level >= 70 {
            "battery-level-80-charging-symbolic"
        } else if level >= 50 {
            "battery-level-60-charging-symbolic"
        } else if level >= 30 {
            "battery-level-40-charging-symbolic"
        } else {
            "battery-level-20-charging-symbolic"
        }
    } else if level >= 90 {
        "battery-level-100-symbolic"
    } else if level >= 70 {
        "battery-level-80-symbolic"
    } else if level >= 50 {
        "battery-level-60-symbolic"
    } else if level >= 30 {
        "battery-level-40-symbolic"
    } else if level >= 15 {
        "battery-level-20-symbolic"
    } else {
        "battery-level-10-symbolic"
    }
}

pub fn power_state_text(pct: Option<u8>, status: Option<&str>, watts: Option<f64>) -> String {
    match pct {
        Some(p) => {
            let st = status.unwrap_or("");
            if st.eq_ignore_ascii_case("charging") {
                match watts.filter(|w| w.is_finite() && *w > 0.2) {
                    Some(w) => format!("{p}% · +{w:.1} W"),
                    None => format!("{p}% · Charging"),
                }
            } else if st.eq_ignore_ascii_case("discharging") {
                match watts.filter(|w| w.is_finite() && *w > 0.2) {
                    Some(w) => format!("{p}% · {w:.1} W"),
                    None => format!("{p}% · Battery"),
                }
            } else if st.eq_ignore_ascii_case("full") || st.eq_ignore_ascii_case("fully-charged") {
                format!("{p}% · Full")
            } else {
                format!("{p}% · AC")
            }
        }
        None => "AC Power".into(),
    }
}

pub fn pwm_to_pct(pwm: i64) -> f64 {
    (pwm.clamp(0, 255) as f64) / 255.0 * 100.0
}

#[allow(clippy::too_many_arguments)]
pub fn bubble_rect(
    px: f64,
    py: f64,
    tw: f64,
    th: f64,
    plot_l: f64,
    plot_t: f64,
    plot_r: f64,
    plot_b: f64,
) -> (f64, f64) {
    let bw = tw + 12.0;
    let bh = th + 8.0;
    let mut bx = px - bw * 0.5;
    let mut by = py - bh - 10.0;
    if by < plot_t + 2.0 {
        by = (py + 12.0).min((plot_b - bh - 2.0).max(plot_t + 2.0));
    }
    if bx < plot_l + 2.0 {
        bx = plot_l + 2.0;
    } else if bx + bw > plot_r - 2.0 {
        bx = (plot_r - bw - 2.0).max(plot_l + 2.0);
    }
    (bx, by)
}

// -- Formatting helpers --

pub fn temp_value(c: f64, unit: &str) -> f64 {
    if unit == "F" {
        c * 1.8 + 32.0
    } else {
        c
    }
}

pub fn fmt_temp(c: Option<f64>, unit: &str) -> String {
    match c {
        Some(v) if v.is_finite() => {
            let conv = temp_value(v, unit);
            let sym = if unit == "F" { "°F" } else { "°C" };
            format!("{conv:.0} {sym}")
        }
        _ => "–".into(),
    }
}

pub fn fmt_percent(v: Option<f64>) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{x:.0}%"),
        _ => "–".into(),
    }
}

pub fn fmt_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn fmt_rate_bps(bps: f64) -> String {
    if !bps.is_finite() || bps < 0.0 {
        return "0 B/s".into();
    }
    const K: f64 = 1024.0;
    const M: f64 = K * 1024.0;
    const G: f64 = M * 1024.0;
    if bps >= G {
        format!("{:.2} GiB/s", bps / G)
    } else if bps >= M {
        format!("{:.1} MiB/s", bps / M)
    } else if bps >= K {
        format!("{:.0} KiB/s", bps / K)
    } else {
        format!("{bps:.0} B/s")
    }
}

pub fn fmt_rate_bits(bps: f64) -> String {
    if !bps.is_finite() || bps < 0.0 {
        return "0 b/s".into();
    }
    let bits = bps * 8.0;
    const K: f64 = 1000.0;
    const M: f64 = K * 1000.0;
    const G: f64 = M * 1000.0;
    if bits >= G {
        format!("{:.2} Gbps", bits / G)
    } else if bits >= M {
        format!("{:.1} Mbps", bits / M)
    } else if bits >= K {
        format!("{:.0} Kbps", bits / K)
    } else {
        format!("{bits:.0} b/s")
    }
}

pub fn fmt_mhz(mhz: Option<f64>) -> String {
    match mhz {
        Some(m) if m.is_finite() => {
            if m >= 1000.0 {
                format!("{:.2} GHz", m / 1000.0)
            } else {
                format!("{m:.0} MHz")
            }
        }
        _ => "–".into(),
    }
}

pub fn fmt_watts(w: Option<f64>) -> String {
    match w {
        Some(val) if val.is_finite() => format!("{val:.1} W"),
        _ => "–".into(),
    }
}

pub fn fmt_thousands(n: u64) -> String {
    let raw = n.to_string();
    if raw.len() <= 3 {
        return raw;
    }
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (idx, ch) in raw.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn fmt_rpm(rpm: Option<u32>) -> String {
    match rpm {
        Some(r) => format!("{} rpm", fmt_thousands(u64::from(r))),
        None => "–".into(),
    }
}

pub fn fmt_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "–".into();
    }
    let total = secs.round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

// -- Fan Curves Viewmodel --

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanPreset {
    Silent,
    Balanced,
    Cool,
    Turbo,
}

impl FanPreset {
    pub const ALL: [Self; 4] = [Self::Silent, Self::Balanced, Self::Cool, Self::Turbo];

    pub fn label(self) -> &'static str {
        match self {
            Self::Silent => "Silent",
            Self::Balanced => "Balanced",
            Self::Cool => "Cool",
            Self::Turbo => "Turbo",
        }
    }

    pub fn points(self) -> [FanPoint; 8] {
        let (temps, pwms): ([i64; 8], [i64; 8]) = match self {
            Self::Silent => (
                [35, 45, 55, 65, 72, 80, 88, 95],
                [0, 0, 28, 60, 96, 138, 188, 255],
            ),
            Self::Balanced => (
                [30, 40, 50, 60, 70, 80, 90, 95],
                [20, 42, 72, 110, 148, 190, 228, 255],
            ),
            Self::Cool => (
                [28, 38, 48, 56, 65, 74, 83, 92],
                [45, 72, 102, 136, 172, 206, 236, 255],
            ),
            Self::Turbo => (
                [25, 35, 45, 53, 61, 69, 77, 85],
                [72, 102, 136, 168, 200, 228, 245, 255],
            ),
        };
        std::array::from_fn(|i| FanPoint {
            temp: temps[i],
            pwm: pwms[i],
        })
    }
}

/// Clamp and apply `(temp, pwm)` for `points[idx]` while strictly enforcing monotonic
/// temperatures and non-decreasing PWM with neighbor separation.
pub fn clamp_fan_point(points: &mut [FanPoint], idx: usize, new_temp: i64, new_pwm: i64) {
    if idx >= points.len() {
        return;
    }
    let min_t = if idx == 0 {
        20
    } else {
        points[idx - 1].temp + 1
    };
    let max_t = if idx + 1 >= points.len() {
        110
    } else {
        points[idx + 1].temp - 1
    };
    let min_p = if idx == 0 { 0 } else { points[idx - 1].pwm };
    let max_p = if idx + 1 >= points.len() {
        255
    } else {
        points[idx + 1].pwm
    };
    if min_t <= max_t {
        points[idx].temp = new_temp.clamp(min_t, max_t);
    }
    if min_p <= max_p {
        points[idx].pwm = new_pwm.clamp(min_p, max_p);
    }
}

pub fn nudge_fan_point(points: &mut [FanPoint], idx: usize, delta_temp: i64, delta_pwm: i64) {
    if idx < points.len() {
        let t = points[idx].temp + delta_temp;
        let p = points[idx].pwm + delta_pwm;
        clamp_fan_point(points, idx, t, p);
    }
}

// -- Keyboard Effects Viewmodel --

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectMeta {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub animated: bool,
}

pub const SOFTWARE_EFFECTS: [EffectMeta; 10] = [
    EffectMeta {
        id: "profile",
        title: "Follow power profile",
        description: "Matches Quiet, Balanced, and Performance colours",
        animated: false,
    },
    EffectMeta {
        id: "accent",
        title: "Solid accent",
        description: "Fixed or GTK accent colour with optional breathing",
        animated: false,
    },
    EffectMeta {
        id: "gradient",
        title: "Two-colour wave",
        description: "Smoothly alternates between two chosen colours",
        animated: true,
    },
    EffectMeta {
        id: "rainbow",
        title: "Rainbow spectrum",
        description: "Continuous smooth hue cycle",
        animated: true,
    },
    EffectMeta {
        id: "temperature",
        title: "Thermal reactive",
        description: "Shifts cool blue to amber/red with CPU or GPU temp",
        animated: true,
    },
    EffectMeta {
        id: "cpu",
        title: "CPU load meter",
        description: "Responds in real time to processor utilisation",
        animated: true,
    },
    EffectMeta {
        id: "night",
        title: "Night warm dim",
        description: "Dims to warm amber on a nightly schedule",
        animated: false,
    },
    EffectMeta {
        id: "audio",
        title: "Audio pulse",
        description: "Pulses backlight brightness with PipeWire audio",
        animated: true,
    },
    EffectMeta {
        id: "spectrum",
        title: "Music spectrum",
        description: "Maps bass/mid/treble balance onto hue",
        animated: true,
    },
    EffectMeta {
        id: "ambient",
        title: "Screen ambient",
        description: "Samples average display edge colour via GStreamer",
        animated: true,
    },
];

pub fn parse_hex_color_rgb(hex: &str) -> Option<[u8; 3]> {
    let s = hex.strip_prefix('#').unwrap_or(hex);
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some([r, g, b])
}

pub fn format_hex_rgb(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

// -- Disk Usage Geometry (Treemap + Sunburst + Contrast Ink) --

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TreemapRect {
    pub index: usize,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SunburstArc {
    pub index: usize,
    pub start_rad: f64,
    pub end_rad: f64,
    pub inner_r: f64,
    pub outer_r: f64,
}

/// Squarified treemap partition preserving total non-negative area within `[x, x+w] x [y, y+h]`.
pub fn squarify_rects(weights: &[f64], x: f64, y: f64, w: f64, h: f64) -> Vec<TreemapRect> {
    if weights.is_empty() || w <= 0.0 || h <= 0.0 {
        return Vec::new();
    }
    let indexed: Vec<(usize, f64)> = weights
        .iter()
        .enumerate()
        .filter(|(_, &wt)| wt.is_finite() && wt > 0.0)
        .map(|(i, &wt)| (i, wt))
        .collect();
    if indexed.is_empty() {
        return Vec::new();
    }
    let sum: f64 = indexed.iter().map(|(_, wt)| *wt).sum();
    if sum <= 0.0 {
        return Vec::new();
    }
    let total_area = w * h;
    let areas: Vec<(usize, f64)> = indexed
        .into_iter()
        .map(|(i, wt)| (i, (wt / sum) * total_area))
        .collect();

    let mut out = Vec::with_capacity(areas.len());
    let mut rx = x;
    let mut ry = y;
    let mut rw = w;
    let mut rh = h;
    let mut pos = 0usize;

    while pos < areas.len() {
        let short_side = rw.min(rh);
        if short_side <= 0.0 {
            break;
        }
        let mut row = vec![areas[pos]];
        pos += 1;
        let mut row_sum = row[0].1;
        while pos < areas.len() {
            let next = areas[pos];
            let worst_before = worst_aspect(&row, row_sum, short_side);
            let mut trial = row.clone();
            trial.push(next);
            let worst_after = worst_aspect(&trial, row_sum + next.1, short_side);
            if worst_after <= worst_before {
                row.push(next);
                row_sum += next.1;
                pos += 1;
            } else {
                break;
            }
        }
        if rw >= rh {
            let col_w = (row_sum / rh).min(rw);
            let mut cy = ry;
            for (idx, area) in row {
                let ih = if row_sum > 0.0 {
                    (area / row_sum) * rh
                } else {
                    0.0
                };
                out.push(TreemapRect {
                    index: idx,
                    x: rx,
                    y: cy,
                    w: col_w,
                    h: ih,
                });
                cy += ih;
            }
            rx += col_w;
            rw = (rw - col_w).max(0.0);
        } else {
            let row_h = (row_sum / rw).min(rh);
            let mut cx = rx;
            for (idx, area) in row {
                let iw = if row_sum > 0.0 {
                    (area / row_sum) * rw
                } else {
                    0.0
                };
                out.push(TreemapRect {
                    index: idx,
                    x: cx,
                    y: ry,
                    w: iw,
                    h: row_h,
                });
                cx += iw;
            }
            ry += row_h;
            rh = (rh - row_h).max(0.0);
        }
    }
    out
}

fn worst_aspect(row: &[(usize, f64)], sum: f64, width: f64) -> f64 {
    if sum <= 0.0 || width <= 0.0 {
        return f64::INFINITY;
    }
    let w2 = width * width;
    let s2 = sum * sum;
    let mut max_a = 0.0_f64;
    let mut min_a = f64::INFINITY;
    for &(_, a) in row {
        max_a = max_a.max(a);
        min_a = min_a.min(a);
    }
    if min_a <= 0.0 {
        return f64::INFINITY;
    }
    ((w2 * max_a) / s2).max(s2 / (w2 * min_a))
}

pub fn sunburst_arcs(
    weights: &[f64],
    start_rad: f64,
    end_rad: f64,
    inner_r: f64,
    outer_r: f64,
) -> Vec<SunburstArc> {
    if weights.is_empty() || end_rad <= start_rad || outer_r <= inner_r {
        return Vec::new();
    }
    let total: f64 = weights
        .iter()
        .copied()
        .filter(|w| w.is_finite() && *w > 0.0)
        .sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let span = end_rad - start_rad;
    let mut cursor = start_rad;
    let mut out = Vec::new();
    for (idx, &wt) in weights.iter().enumerate() {
        if !wt.is_finite() || wt <= 0.0 {
            continue;
        }
        let sweep = (wt / total) * span;
        out.push(SunburstArc {
            index: idx,
            start_rad: cursor,
            end_rad: cursor + sweep,
            inner_r,
            outer_r,
        });
        cursor += sweep;
    }
    out
}

/// Choose crisp high-contrast ink (`light` or `dark`) achieving >= 4.5:1 WCAG contrast on `bg`.
pub fn pick_contrast_ink(bg: (f64, f64, f64)) -> (f64, f64, f64) {
    let light_ink = (0.96, 0.94, 0.95);
    let dark_ink = (0.14, 0.09, 0.11);
    if wcag_contrast_ratio(light_ink, bg) >= wcag_contrast_ratio(dark_ink, bg) {
        light_ink
    } else {
        dark_ink
    }
}

pub fn pick_contrast_ink_with_ratio(bg: (f64, f64, f64)) -> ((f64, f64, f64), f64) {
    let light_ink = (0.96, 0.94, 0.95);
    let dark_ink = (0.14, 0.09, 0.11);
    let rl = wcag_contrast_ratio(light_ink, bg);
    let rd = wcag_contrast_ratio(dark_ink, bg);
    if rl >= rd {
        (light_ink, rl)
    } else {
        (dark_ink, rd)
    }
}

// -- Keyboard Preview, Palettes & Forms (f532e93 viewmodels_keyboard.py parity) --

pub const BREATHE_PERIODS: [f64; 3] = [6.0, 4.0, 2.5];
pub const GRADIENT_DIP: f64 = 0.3;
pub const DEFAULT_COLOUR2: [u8; 3] = [210, 184, 142];
pub const BRIGHTNESS_NAMES: [&str; 4] = ["Off", "Low", "Med", "High"];

pub const PALETTES: [(&str, [u8; 3], [u8; 3]); 6] = [
    ("Wine & Gold", [158, 42, 71], [210, 184, 142]),
    ("Wine & Ivory", [158, 42, 71], [242, 232, 218]),
    ("Ice", [47, 111, 223], [191, 230, 255]),
    ("Sunset", [255, 94, 58], [122, 28, 52]),
    ("Ocean", [11, 79, 138], [34, 193, 195]),
    ("Neon", [255, 43, 214], [0, 229, 255]),
];

pub fn speed_index(raw: u32) -> usize {
    match raw {
        0xE1 | 0 => 0,
        0xEB | 1 => 1,
        0xF5 | 2 => 2,
        _ => 1,
    }
}

pub fn hardware_two_colour(device_type: Option<u32>) -> bool {
    device_type.is_none_or(|d| d != TUF_DEVICE_TYPE)
}

pub fn is_animated(effect: &KbdEffect) -> bool {
    matches!(effect.mode, 1 | 2 | 3 | 10 | 12)
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    let h = h.rem_euclid(1.0) * 6.0;
    let i = h.floor() as i32;
    let f = h - f64::from(i);
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

pub fn two_colour_breathe(
    a: [u8; 3],
    b: [u8; 3],
    t: f64,
    period: f64,
    dip: f64,
) -> (f64, f64, f64) {
    let k = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * ((t / period.max(1e-6)) % 1.0)).cos();
    let d = dip.clamp(0.0, 1.0);
    let s = 1.0 - d * (std::f64::consts::PI * k).sin();
    let r = (f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * k) / 255.0 * s;
    let g = (f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * k) / 255.0 * s;
    let bl = (f64::from(a[2]) + (f64::from(b[2]) - f64::from(a[2])) * k) / 255.0 * s;
    (r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), bl.clamp(0.0, 1.0))
}

pub fn preview_colour(
    effect: &KbdEffect,
    t: f64,
    x: f64,
    brightness: u32,
    breathe: &str,
) -> (f64, f64, f64) {
    let si = speed_index(effect.speed);
    let period = [4.0, 2.5, 1.4][si];
    let c1 = (
        f64::from(effect.colour1[0]) / 255.0,
        f64::from(effect.colour1[1]) / 255.0,
        f64::from(effect.colour1[2]) / 255.0,
    );
    let c2 = (
        f64::from(effect.colour2[0]) / 255.0,
        f64::from(effect.colour2[1]) / 255.0,
        f64::from(effect.colour2[2]) / 255.0,
    );
    let m = effect.mode;
    let col = if m == 2 || m == 3 {
        let sign = if effect.direction == 1 { -1.0 } else { 1.0 };
        let hue = (t / period * 0.25 + if m == 3 { sign * x * 0.6 } else { 0.0 }).rem_euclid(1.0);
        hsv_to_rgb(hue, 0.85, 1.0)
    } else if m == 1 && breathe == "blend" {
        two_colour_breathe(
            effect.colour1,
            effect.colour2,
            t,
            BREATHE_PERIODS[si],
            GRADIENT_DIP,
        )
    } else if m == 1 {
        let phase = (t / period).rem_euclid(2.0);
        let k = 0.5 - 0.5 * (std::f64::consts::PI * 2.0 * (phase % 1.0)).cos();
        let has_c2 = effect.colour2 != [0, 0, 0];
        let base = if phase < 1.0 || breathe == "single" || !has_c2 {
            c1
        } else {
            c2
        };
        (base.0 * k, base.1 * k, base.2 * k)
    } else if m == 10 {
        let k = 0.35 + 0.65 * (0.5 - 0.5 * (std::f64::consts::PI * 2.0 * t / period).cos());
        (c1.0 * k, c1.1 * k, c1.2 * k)
    } else if m == 12 {
        if ((t / period * 2.0).rem_euclid(1.0)) < 0.5 {
            c1
        } else {
            (0.0, 0.0, 0.0)
        }
    } else {
        c1
    };
    let level = [0.0, 0.45, 0.72, 1.0][brightness.min(3) as usize];
    (col.0 * level, col.1 * level, col.2 * level)
}

#[derive(Debug, Clone)]
pub struct FrameGate {
    fast: f64,
    slow: f64,
    idle: f64,
    settle_frames: u32,
    slow_cost: f64,
    unchanged: u32,
    cost: f64,
    last: f64,
}

impl Default for FrameGate {
    fn default() -> Self {
        Self::new(15.0, 10.0, 4.0, 30, 0.020)
    }
}

impl FrameGate {
    pub fn new(
        fast_fps: f64,
        slow_fps: f64,
        idle_hz: f64,
        settle_frames: u32,
        slow_cost_s: f64,
    ) -> Self {
        Self {
            fast: 1.0 / fast_fps.max(1.0),
            slow: 1.0 / slow_fps.max(1.0),
            idle: 1.0 / idle_hz.max(0.5),
            settle_frames,
            slow_cost: slow_cost_s,
            unchanged: 0,
            cost: 0.0,
            last: -1e9,
        }
    }

    pub fn interval(&self) -> f64 {
        if self.unchanged >= self.settle_frames {
            self.idle
        } else if self.cost > self.slow_cost {
            self.slow
        } else {
            self.fast
        }
    }

    pub fn due(&mut self, now: f64) -> bool {
        if now - self.last >= self.interval() - 0.002 {
            self.last = now;
            true
        } else {
            false
        }
    }

    pub fn add_cost(&mut self, c: f64) {
        if self.cost == 0.0 {
            self.cost = c;
        } else {
            self.cost = self.cost * 0.8 + c * 0.2;
        }
    }

    pub fn wake(&mut self) {
        self.unchanged = 0;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbdControls {
    pub colour1: bool,
    pub colour2: bool,
    pub speed: bool,
    pub direction: bool,
    pub blend: bool,
    pub palettes: bool,
    pub colour1_title: &'static str,
    pub summary: &'static str,
    pub breathe: &'static str,
}

pub fn kbd_controls(mode: u32, device_type: Option<u32>, blend: bool) -> KbdControls {
    let hw2 = hardware_two_colour(device_type);
    let offer_blend = mode == 1 && !hw2;
    let uses_c1 = matches!(mode, 0 | 1 | 4 | 6 | 7 | 8 | 10 | 11 | 12);
    let uses_c2 = matches!(mode, 1 | 4);
    let two = uses_c2 && (hw2 || (offer_blend && blend));
    let uses_speed = matches!(mode, 1..=8);
    let uses_dir = mode == 3;
    let (summary, breathe) = if mode == 1 && hw2 {
        ("Breathe: Colour 1 – Colour 2.", "alternate")
    } else if mode == 1 && two {
        ("Breathe: Colour 1 – Colour 2, a smooth fade.", "blend")
    } else if mode == 1 {
        (
            "Breathe: colour – off. This keyboard's firmware has one colour slot.",
            "single",
        )
    } else if mode == 4 && !hw2 {
        (
            "Stars: the colour twinkles (this keyboard's firmware has one colour slot).",
            "alternate",
        )
    } else {
        let sum = match mode {
            0 => "Static: one steady colour.",
            2 => "Colour cycle: walks round the colour wheel. Speed only.",
            3 => "Rainbow wave: a rainbow moving across the keys.",
            4 => "Stars: Colour 1 and Colour 2 twinkle.",
            5 => "Rain: colours fall down the keys.",
            6 => "Highlight: the colour follows the keys.",
            7 => "Laser: the colour sweeps across.",
            8 => "Ripple: the colour ripples out.",
            10 => "Pulse: the colour pulses.",
            11 => "Comet: the colour streaks across.",
            12 => "Flash: the colour blinks.",
            _ => aura_mode_name(mode).unwrap_or("Effect"),
        };
        (sum, "alternate")
    };
    KbdControls {
        colour1: uses_c1,
        colour2: two,
        speed: uses_speed,
        direction: uses_dir,
        blend: offer_blend,
        palettes: two,
        colour1_title: if two { "Colour 1" } else { "Colour" },
        summary,
        breathe,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassifiedCulprit {
    pub pid: u32,
    pub name: String,
    pub reason: String,
    pub penalty_w: f64,
    pub held_devices: Vec<String>,
    pub is_compositor: bool,
    pub is_closeable_user_app: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DgpuWakeAnalysis {
    pub headline: String,
    pub guidance: String,
    pub compositor_names: Vec<String>,
    pub closeable_apps: Vec<ClassifiedCulprit>,
    pub all: Vec<ClassifiedCulprit>,
}

pub fn is_compositor_or_display_server(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "gnome-shell"
            | "xwayland"
            | "mutter"
            | "kwin_wayland"
            | "kwin_x11"
            | "sway"
            | "hyprland"
            | "xorg"
            | "plasmashell"
            | "weston"
            | "labwc"
    )
}

pub fn is_system_service_proc(pid: u32, name: &str) -> bool {
    if pid <= 10 {
        return true;
    }
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "systemd" | "dbus-daemon" | "dbus-broker" | "nvidia-persistenced" | "supergfxd" | "asusd"
    )
}

pub fn classify_dgpu_culprits(rep: &DgpuCulpritReport) -> DgpuWakeAnalysis {
    if !rep.present {
        return DgpuWakeAnalysis {
            headline: "No NVIDIA discrete GPU detected".into(),
            guidance: "This laptop is running solely on integrated graphics.".into(),
            compositor_names: Vec::new(),
            closeable_apps: Vec::new(),
            all: Vec::new(),
        };
    }
    if !rep.dgpu_active {
        return DgpuWakeAnalysis {
            headline: "GPU is asleep (D3cold)".into(),
            guidance: "Drawing ~0 W. Apps are not keeping the discrete GPU powered on.".into(),
            compositor_names: Vec::new(),
            closeable_apps: Vec::new(),
            all: Vec::new(),
        };
    }

    let mut compositor_names = Vec::new();
    let mut closeable_apps = Vec::new();
    let mut all = Vec::with_capacity(rep.culprits.len());
    for c in &rep.culprits {
        let is_comp = is_compositor_or_display_server(&c.name);
        let is_sys = is_system_service_proc(c.pid, &c.name);
        let closeable = !is_comp && !is_sys && c.pid > 0;
        let item = ClassifiedCulprit {
            pid: c.pid,
            name: c.name.clone(),
            reason: c.reason.clone(),
            penalty_w: c.estimated_penalty_w,
            held_devices: c.held_devices.clone(),
            is_compositor: is_comp,
            is_closeable_user_app: closeable,
        };
        if is_comp && !compositor_names.contains(&c.name) {
            compositor_names.push(c.name.clone());
        }
        if closeable {
            closeable_apps.push(item.clone());
        }
        all.push(item);
    }

    let (headline, guidance) = if all.is_empty() {
        (
            "GPU is briefly awake".to_string(),
            "No active process handles remain; it should enter D3cold sleep within a few seconds."
                .to_string(),
        )
    } else if closeable_apps.is_empty() && !compositor_names.is_empty() {
        (
            format!(
                "Desktop compositor holding GPU ({})",
                compositor_names.join(", ")
            ),
            "In Hybrid mode the display server keeps a lightweight handle open. Switch to Integrated mode when unplugged for maximum battery life.".to_string(),
        )
    } else if !closeable_apps.is_empty() {
        let n = closeable_apps.len();
        let mut msg = format!(
            "{n} background or desktop app{} holding the dGPU open.",
            if n == 1 { " is" } else { "s are" }
        );
        if !compositor_names.is_empty() {
            msg.push_str(&format!(
                " Compositor processes ({}) also hold display handles.",
                compositor_names.join(", ")
            ));
        }
        (
            format!(
                "{n} user app{} keeping GPU awake",
                if n == 1 { "" } else { "s" }
            ),
            msg,
        )
    } else {
        (
            format!("{} process(es) holding GPU awake", all.len()),
            rep.note.clone(),
        )
    };

    DgpuWakeAnalysis {
        headline,
        guidance,
        compositor_names,
        closeable_apps,
        all,
    }
}

/// Format a `(min, max, avg)` Celsius window into a unit-aware range summary.
pub fn fmt_temp_range_summary(stats: Option<(f64, f64, f64)>, temp_unit: &str) -> String {
    let Some((lo_c, hi_c, avg_c)) = stats else {
        return "–".into();
    };
    if !lo_c.is_finite() || !hi_c.is_finite() || !avg_c.is_finite() {
        return "–".into();
    }
    let sym = if temp_unit == "F" { "°F" } else { "°C" };
    let lo = temp_value(lo_c, temp_unit).round();
    let hi = temp_value(hi_c, temp_unit).round();
    let avg = temp_value(avg_c, temp_unit).round();
    if (hi - lo).abs() < 0.5 {
        format!("Steady {lo:.0} {sym}")
    } else {
        format!("{lo:.0}–{hi:.0} {sym} · avg {avg:.0} {sym}")
    }
}

#[cfg(test)]
mod dgpu_assistant_tests {
    use super::*;
    use asusius_sys::culprits::WakeCulprit;

    #[test]
    fn classifies_compositor_vs_closeable_user_apps() {
        let rep = DgpuCulpritReport {
            present: true,
            pci_addr: Some("0000:01:00.0".into()),
            runtime_status: Some("active".into()),
            power_state: Some("D0".into()),
            dgpu_active: true,
            on_ac: Some(false),
            power_w: Some(4.2),
            culprits: vec![
                WakeCulprit {
                    pid: 1001,
                    name: "gnome-shell".into(),
                    cmdline: "gnome-shell".into(),
                    app_id: None,
                    vram_bytes: None,
                    nvml_kind: None,
                    held_devices: vec!["/dev/nvidia0".into()],
                    estimated_penalty_w: 4.2,
                    reason: "DRM".into(),
                },
                WakeCulprit {
                    pid: 4512,
                    name: "blender".into(),
                    cmdline: "blender".into(),
                    app_id: Some("blender.desktop".into()),
                    vram_bytes: Some(512_000_000),
                    nvml_kind: Some("C".into()),
                    held_devices: vec!["/dev/nvidiactl".into()],
                    estimated_penalty_w: 4.2,
                    reason: "CUDA".into(),
                },
            ],
            note: String::new(),
        };
        let out = classify_dgpu_culprits(&rep);
        assert_eq!(out.compositor_names, vec!["gnome-shell"]);
        assert_eq!(out.closeable_apps.len(), 1);
        assert_eq!(out.closeable_apps[0].name, "blender");
        assert!(out.headline.contains("1 user app"));
    }

    #[test]
    fn reports_compositor_only_cleanly() {
        let rep = DgpuCulpritReport {
            present: true,
            pci_addr: None,
            runtime_status: Some("active".into()),
            power_state: Some("D0".into()),
            dgpu_active: true,
            on_ac: Some(true),
            power_w: Some(3.1),
            culprits: vec![WakeCulprit {
                pid: 2222,
                name: "Xwayland".into(),
                cmdline: "Xwayland".into(),
                app_id: None,
                vram_bytes: None,
                nvml_kind: None,
                held_devices: vec!["/dev/nvidia0".into()],
                estimated_penalty_w: 3.1,
                reason: "held".into(),
            }],
            note: String::new(),
        };
        let out = classify_dgpu_culprits(&rep);
        assert!(out.closeable_apps.is_empty());
        assert!(out.headline.contains("Desktop compositor"));
        assert!(out.guidance.contains("Integrated"));
    }

    #[test]
    fn fmt_rate_bits_scales_decimal_units() {
        assert_eq!(fmt_rate_bits(0.0), "0 b/s");
        assert_eq!(fmt_rate_bits(-1.0), "0 b/s");
        assert_eq!(fmt_rate_bits(f64::NAN), "0 b/s");
        assert_eq!(fmt_rate_bits(125.0), "1 Kbps");
        assert_eq!(fmt_rate_bits(12_500_000.0), "100.0 Mbps");
        assert_eq!(fmt_rate_bits(125_000_000.0), "1.00 Gbps");
    }

    #[test]
    fn fmt_temp_range_summary_handles_empty_steady_and_units() {
        assert_eq!(fmt_temp_range_summary(None, "C"), "–");
        assert_eq!(
            fmt_temp_range_summary(Some((70.0, 70.2, 70.1)), "C"),
            "Steady 70 °C"
        );
        assert_eq!(
            fmt_temp_range_summary(Some((80.0, 92.0, 86.4)), "C"),
            "80–92 °C · avg 86 °C"
        );
        assert_eq!(
            fmt_temp_range_summary(Some((0.0, 100.0, 50.0)), "F"),
            "32–212 °F · avg 122 °F"
        );
    }
}
