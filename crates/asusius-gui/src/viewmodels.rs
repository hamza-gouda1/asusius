// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Display-free viewmodels: formatters, fan curve presets/editing, keyboard effects,
//! treemap/sunburst disk geometry, WCAG ink picking, and the 21-page navigation registry.

use asusius_core::models::FanPoint;

use crate::palette::wcag_contrast_ratio;

// -- Navigation Registry (exact 21 pages matching Python window.py) --

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavSection {
    Monitor,
    Control,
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
        title: "Overview",
        icon_name: "view-grid-symbolic",
        section: NavSection::Monitor,
        keywords: "dashboard summary home",
        parkable: false,
        sample_hz: 1,
    },
    NavEntry {
        key: "processes",
        title: "Processes",
        icon_name: "system-run-symbolic",
        section: NavSection::Monitor,
        keywords: "apps tasks top kill priority",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "services",
        title: "Services",
        icon_name: "application-x-executable-symbolic",
        section: NavSection::Monitor,
        keywords: "systemd daemon unit service",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "cpu",
        title: "CPU",
        icon_name: "cpu-symbolic",
        section: NavSection::Monitor,
        keywords: "processor cores frequency rapl governor",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "memory",
        title: "Memory",
        icon_name: "drive-harddisk-solidstate-symbolic",
        section: NavSection::Monitor,
        keywords: "ram swap zram zswap psi",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "dgpu",
        title: "Discrete GPU",
        icon_name: "video-display-symbolic",
        section: NavSection::Monitor,
        keywords: "nvidia rtx vram d3cold",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "igpu",
        title: "Integrated GPU",
        icon_name: "video-display-symbolic",
        section: NavSection::Monitor,
        keywords: "intel amd rc6 fdinfo drm",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "fanmon",
        title: "Fans & Sensors",
        icon_name: "weather-windy-symbolic",
        section: NavSection::Monitor,
        keywords: "rpm thermal hwmon temp",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "storage",
        title: "Storage",
        icon_name: "drive-harddisk-symbolic",
        section: NavSection::Monitor,
        keywords: "disk nvme mount analyzer treemap",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "network",
        title: "Network",
        icon_name: "network-wireless-symbolic",
        section: NavSection::Monitor,
        keywords: "wifi ethernet rx tx signal",
        parkable: true,
        sample_hz: 2,
    },
    NavEntry {
        key: "performance",
        title: "Performance",
        icon_name: "power-profile-performance-symbolic",
        section: NavSection::Control,
        keywords: "profile quiet balanced limits ppt scenarios game mode",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "fans",
        title: "Fan Curves",
        icon_name: "weather-windy-symbolic",
        section: NavSection::Control,
        keywords: "fan curve cpu gpu pwm",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "gpu",
        title: "GPU Mode",
        icon_name: "video-display-symbolic",
        section: NavSection::Control,
        keywords: "hybrid integrated mux supergfxd culprits",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "display",
        title: "Display",
        icon_name: "preferences-desktop-display-symbolic",
        section: NavSection::Control,
        keywords: "refresh rate hz overdrive vrr mutter",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "gestures",
        title: "Touchpad & Gestures",
        icon_name: "input-touchpad-symbolic",
        section: NavSection::Control,
        keywords: "touchpad swipe pinch quick settings",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "battery",
        title: "Battery & Health",
        icon_name: "battery-good-symbolic",
        section: NavSection::Control,
        keywords: "charge limit wear cycle upower history analytics",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "keyboard",
        title: "Keyboard Lighting",
        icon_name: "input-keyboard-symbolic",
        section: NavSection::Control,
        keywords: "rgb aura backlight brightness effects",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "automation",
        title: "Automation",
        icon_name: "preferences-system-time-symbolic",
        section: NavSection::Control,
        keywords: "rules triggers actions daemon",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "agent",
        title: "Agent Access",
        icon_name: "security-high-symbolic",
        section: NavSection::Control,
        keywords: "mcp claude permissions approvals audit",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "updates",
        title: "Updates",
        icon_name: "software-update-available-symbolic",
        section: NavSection::Control,
        keywords: "apt snap flatpak firmware cve changelog",
        parkable: true,
        sample_hz: 1,
    },
    NavEntry {
        key: "about",
        title: "About",
        icon_name: "help-about-symbolic",
        section: NavSection::Control,
        keywords: "diagnostics hardware quirks version license",
        parkable: true,
        sample_hz: 1,
    },
];

pub fn find_nav_entry(key: &str) -> Option<&'static NavEntry> {
    NAV_ENTRIES.iter().find(|e| e.key == key)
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

pub fn fmt_rpm(rpm: Option<u32>) -> String {
    match rpm {
        Some(r) => format!("{r} RPM"),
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
