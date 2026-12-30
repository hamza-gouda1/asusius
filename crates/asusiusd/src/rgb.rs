// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use asusius_core::config::{config_dir, state_dir, write_json_atomic, EffectsConfig};
use asusius_core::models::{KbdEffect, Profile};
use asusius_sys::dbus::DbusTransport;
use asusius_sys::subproc::{AmbientMonitor, AudioLevels, AudioMonitor};
use asusius_sys::sysfs::SysfsBackend;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FRAME_HZ: f64 = 60.0;
const BORDEAUX_DEFAULT: [u8; 3] = [158, 42, 71];
const BRAND_GOLD: [u8; 3] = [210, 184, 142];
const BLUE_COOL: [u8; 3] = [47, 111, 223];
const RED_HOT: [u8; 3] = [224, 24, 45];
const MAX_JOURNAL_FRAMES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EffectsStatus {
    pub running: bool,
    pub effect: Option<String>,
    pub rgb: Option<String>,
    pub error: Option<String>,
    pub waiting: Option<String>,
    #[serde(rename = "override")]
    pub is_override: bool,
    pub backlight_off: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbdRecoveryState {
    pub version: u32,
    pub active_effect: String,
    pub saved_effect: Option<KbdEffect>,
    #[serde(default)]
    pub saved_static: Option<KbdEffect>,
    #[serde(default)]
    pub frames: Vec<KbdEffect>,
    pub dirty: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RgbInputs {
    pub profile: Option<Profile>,
    pub cpu_temp_c: Option<f64>,
    pub gpu_temp_c: Option<f64>,
    pub cpu_load: Option<f64>,
    pub local_minutes_of_day: u32,
    pub theme_accent: Option<[u8; 3]>,
    pub audio: Option<AudioLevels>,
    pub ambient: Option<[u8; 3]>,
}

#[derive(Debug, Clone, Default)]
pub struct Smoother {
    cur: Option<[f64; 3]>,
}

impl Smoother {
    pub fn reset(&mut self) {
        self.cur = None;
    }

    pub fn step(&mut self, target: [u8; 3], dt_s: f64, tau_s: f64) -> [u8; 3] {
        let tf = [target[0] as f64, target[1] as f64, target[2] as f64];
        if tau_s <= 0.001 || dt_s <= 0.0 {
            self.cur = Some(tf);
            return target;
        }
        let prev = match self.cur {
            Some(c) => c,
            None => {
                self.cur = Some(tf);
                return target;
            }
        };
        let k = 1.0 - (-dt_s / tau_s).exp();
        let next = [
            prev[0] + (tf[0] - prev[0]) * k,
            prev[1] + (tf[1] - prev[1]) * k,
            prev[2] + (tf[2] - prev[2]) * k,
        ];
        self.cur = Some(next);
        [
            next[0].round().clamp(0.0, 255.0) as u8,
            next[1].round().clamp(0.0, 255.0) as u8,
            next[2].round().clamp(0.0, 255.0) as u8,
        ]
    }
}

pub fn blend_rgb(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] {
    let f = t.clamp(0.0, 1.0);
    [
        (a[0] as f64 + (b[0] as f64 - a[0] as f64) * f).round() as u8,
        (a[1] as f64 + (b[1] as f64 - a[1] as f64) * f).round() as u8,
        (a[2] as f64 + (b[2] as f64 - a[2] as f64) * f).round() as u8,
    ]
}

pub fn scale_rgb(rgb: [u8; 3], factor: f64) -> [u8; 3] {
    let f = factor.clamp(0.0, 1.0);
    [
        (rgb[0] as f64 * f).round().clamp(0.0, 255.0) as u8,
        (rgb[1] as f64 * f).round().clamp(0.0, 255.0) as u8,
        (rgb[2] as f64 * f).round().clamp(0.0, 255.0) as u8,
    ]
}

pub fn rgb_distance(a: [u8; 3], b: [u8; 3]) -> f64 {
    let dr = a[0] as f64 - b[0] as f64;
    let dg = a[1] as f64 - b[1] as f64;
    let db = a[2] as f64 - b[2] as f64;
    (dr * dr + dg * dg + db * db).sqrt()
}

pub fn rgb_to_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

pub fn gradient_stops(stops: &[[u8; 3]], t: f64) -> [u8; 3] {
    if stops.is_empty() {
        return BORDEAUX_DEFAULT;
    }
    if stops.len() == 1 {
        return stops[0];
    }
    let u = t.clamp(0.0, 1.0) * (stops.len() - 1) as f64;
    let idx = (u.floor() as usize).min(stops.len() - 2);
    blend_rgb(stops[idx], stops[idx + 1], u - idx as f64)
}

pub fn boost_saturation(rgb: [u8; 3], factor: f64) -> [u8; 3] {
    let rf = rgb[0] as f64 / 255.0;
    let gf = rgb[1] as f64 / 255.0;
    let bf = rgb[2] as f64 / 255.0;
    let maxc = rf.max(gf).max(bf);
    let minc = rf.min(gf).min(bf);
    if (maxc - minc) < 1e-6 || (factor - 1.0).abs() < 1e-6 {
        return rgb;
    }
    let v = maxc;
    let d = maxc - minc;
    let s = (d / maxc * factor).clamp(0.0, 1.0);
    let h = if (maxc - rf).abs() < 1e-9 {
        ((gf - bf) / d).rem_euclid(6.0) / 6.0
    } else if (maxc - gf).abs() < 1e-9 {
        ((bf - rf) / d + 2.0) / 6.0
    } else {
        ((rf - gf) / d + 4.0) / 6.0
    };
    hsv_to_rgb(h, s, v)
}

pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> [u8; 3] {
    let h = h.rem_euclid(1.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let i = (h * 6.0).floor() as i32;
    let f = h * 6.0 - i as f64;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    let (r, g, b) = match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    [
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    ]
}

pub fn parse_param_rgb(v: Option<&Value>, fallback: [u8; 3]) -> [u8; 3] {
    let Some(val) = v else { return fallback };
    if let Some(arr) = val.as_array() {
        if arr.len() == 3 {
            let r = arr[0].as_u64().unwrap_or(fallback[0] as u64).min(255) as u8;
            let g = arr[1].as_u64().unwrap_or(fallback[1] as u64).min(255) as u8;
            let b = arr[2].as_u64().unwrap_or(fallback[2] as u64).min(255) as u8;
            return [r, g, b];
        }
    }
    if let Some(hex_str) = val.as_str() {
        let s = hex_str.trim().trim_start_matches('#');
        if s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&s[0..2], 16),
                u8::from_str_radix(&s[2..4], 16),
                u8::from_str_radix(&s[4..6], 16),
            ) {
                return [r, g, b];
            }
        }
    }
    fallback
}

/// Resolve per-effect parameters supporting both nested `params.<name>.<key>`
/// (Python config schema) and flat top-level `params.<key>` (legacy compatibility).
pub fn param_get<'a>(cfg: &'a EffectsConfig, effect: &str, key: &str) -> Option<&'a Value> {
    if let Some(obj) = cfg.params.get(effect).and_then(|v| v.as_object()) {
        if let Some(v) = obj.get(key) {
            return Some(v);
        }
    }
    cfg.params.get(key)
}

fn param_f64(cfg: &EffectsConfig, effect: &str, key: &str, default: f64, lo: f64, hi: f64) -> f64 {
    param_get(cfg, effect, key)
        .and_then(|v| v.as_f64())
        .filter(|x| x.is_finite())
        .unwrap_or(default)
        .clamp(lo, hi)
}

fn param_str<'a>(cfg: &'a EffectsConfig, effect: &str, key: &str, default: &'a str) -> &'a str {
    param_get(cfg, effect, key)
        .and_then(|v| v.as_str())
        .unwrap_or(default)
}

fn param_bool(cfg: &EffectsConfig, effect: &str, key: &str, default: bool) -> bool {
    param_get(cfg, effect, key)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn param_rgb(cfg: &EffectsConfig, effect: &str, key: &str, fallback: [u8; 3]) -> [u8; 3] {
    parse_param_rgb(param_get(cfg, effect, key), fallback)
}

pub fn effect_max_fps(cfg: &EffectsConfig) -> f64 {
    let active = cfg.active.as_deref().unwrap_or("off");
    let raw: f64 = match active {
        "audio" | "spectrum" => 30.0,
        "gradient" => 20.0,
        "accent" => {
            if param_bool(cfg, "accent", "breathe", false) {
                20.0
            } else {
                1.0
            }
        }
        "rainbow" | "cycle" | "ambient" | "breathe" | "pulse" | "candle" | "ember" => 15.0,
        "temperature" | "cpu" => 8.0,
        "profile" | "night" | "static" => 1.0,
        _ => 2.0,
    };
    let user_fps = (cfg.fps.clamp(1, 60)) as f64;
    raw.min(user_fps).max(1.0)
}

pub fn is_animated_effect(cfg: &EffectsConfig) -> bool {
    match cfg.active.as_deref().unwrap_or("off") {
        "static" | "profile" | "night" => false,
        "accent" => param_bool(cfg, "accent", "breathe", false),
        "off" | "" => false,
        _ => true,
    }
}

pub fn read_bordeaux_theme_accent() -> Option<[u8; 3]> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg_cfg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let xdg_state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/state")));
    for dir in [xdg_cfg, xdg_state].into_iter().flatten() {
        if let Ok(raw) = fs::read_to_string(dir.join("bordeaux-gnome/variant")) {
            let v = raw.trim().to_ascii_lowercase();
            if v.contains("merlot") || v.contains("bordeaux") {
                return Some(BORDEAUX_DEFAULT);
            }
            let parsed = parse_param_rgb(Some(&Value::String(v)), BORDEAUX_DEFAULT);
            return Some(parsed);
        }
    }
    None
}

/// Evaluate software RGB effect colour at time `t_s` with live hardware inputs.
pub fn evaluate_effect_rgb_with_inputs(
    cfg: &EffectsConfig,
    inputs: &RgbInputs,
    t_s: f64,
) -> [u8; 3] {
    let active = cfg.active.as_deref().unwrap_or("off");
    match active {
        "static" => param_rgb(cfg, "static", "colour1", [142, 42, 68]),
        "breathe" | "pulse" => {
            let speed = param_f64(cfg, active, "speed", 1.0, 0.1, 10.0);
            let c1 = param_rgb(cfg, active, "colour1", [142, 42, 68]);
            let c2 = param_rgb(cfg, active, "colour2", [16, 64, 128]);
            let phase = (t_s * speed * 0.5).rem_euclid(1.0);
            let tri = 0.5 - 0.5 * (phase * std::f64::consts::TAU).cos();
            blend_rgb(c1, c2, tri)
        }
        "candle" | "ember" => {
            let speed = param_f64(cfg, active, "speed", 1.0, 0.1, 10.0);
            let c1 = param_rgb(cfg, active, "colour1", [142, 42, 68]);
            let c2 = param_rgb(cfg, active, "colour2", [16, 64, 128]);
            let flicker = 0.72 + 0.28 * (t_s * speed * 7.3).sin().abs();
            blend_rgb(c2, c1, flicker)
        }
        "gradient" => {
            let c1 = param_rgb(cfg, "gradient", "colour1", BORDEAUX_DEFAULT);
            let c2 = param_rgb(cfg, "gradient", "colour2", BRAND_GOLD);
            let period = param_f64(cfg, "gradient", "period", 4.0, 1.5, 30.0);
            let dip = param_f64(cfg, "gradient", "dip", 0.3, 0.0, 1.0);
            let phase = (t_s / period).rem_euclid(1.0);
            let k = 0.5 - 0.5 * (phase * std::f64::consts::TAU).cos();
            let mid = blend_rgb(c1, c2, k);
            scale_rgb(mid, 1.0 - dip * (std::f64::consts::PI * k).sin())
        }
        "rainbow" | "cycle" => {
            if param_get(cfg, active, "period").is_some()
                || param_get(cfg, active, "saturation").is_some()
            {
                let period = param_f64(cfg, active, "period", 20.0, 4.0, 300.0);
                let sat = param_f64(cfg, active, "saturation", 1.0, 0.2, 1.0);
                let h = (t_s / period).rem_euclid(1.0);
                hsv_to_rgb(h, sat, 1.0)
            } else {
                let speed = param_f64(cfg, active, "speed", 1.0, 0.1, 10.0);
                let phase = (t_s * speed * 0.5).rem_euclid(1.0);
                hsv_to_rgb(phase, 1.0, 1.0)
            }
        }
        "profile" => {
            let quiet = param_rgb(cfg, "profile", "quiet", BLUE_COOL);
            let balanced = param_rgb(cfg, "profile", "balanced", BRAND_GOLD);
            let perf = param_rgb(cfg, "profile", "performance", BORDEAUX_DEFAULT);
            match inputs.profile.unwrap_or(Profile::Balanced) {
                Profile::Quiet => quiet,
                Profile::Balanced => balanced,
                Profile::Performance => perf,
            }
        }
        "accent" => {
            let base_c = if param_bool(cfg, "accent", "follow_theme", false) {
                inputs
                    .theme_accent
                    .unwrap_or_else(|| param_rgb(cfg, "accent", "colour", BORDEAUX_DEFAULT))
            } else {
                param_rgb(cfg, "accent", "colour", BORDEAUX_DEFAULT)
            };
            if param_bool(cfg, "accent", "breathe", false) {
                let period = param_f64(cfg, "accent", "period", 4.0, 1.0, 20.0);
                let k = 0.5 - 0.5 * ((t_s / period).rem_euclid(1.0) * std::f64::consts::TAU).cos();
                scale_rgb(base_c, 0.12 + 0.88 * k)
            } else {
                base_c
            }
        }
        "temperature" => {
            let src = param_str(cfg, "temperature", "source", "max");
            let lo = param_f64(cfg, "temperature", "low", 45.0, 20.0, 90.0);
            let mut hi = param_f64(cfg, "temperature", "high", 90.0, 40.0, 110.0);
            if hi <= lo {
                hi = lo + 1.0;
            }
            let cool = param_rgb(cfg, "temperature", "cool", BLUE_COOL);
            let warm = param_rgb(cfg, "temperature", "warm", BRAND_GOLD);
            let hot = param_rgb(cfg, "temperature", "hot", RED_HOT);
            let reading = match src {
                "cpu" => inputs.cpu_temp_c,
                "gpu" => inputs.gpu_temp_c,
                _ => match (inputs.cpu_temp_c, inputs.gpu_temp_c) {
                    (Some(c), Some(g)) => Some(c.max(g)),
                    (Some(c), None) => Some(c),
                    (None, Some(g)) => Some(g),
                    (None, None) => None,
                },
            };
            let Some(temp) = reading else {
                return warm;
            };
            let t = (temp - lo) / (hi - lo);
            gradient_stops(&[cool, warm, hot], t)
        }
        "cpu" => {
            let lo = param_f64(cfg, "cpu", "low", 5.0, 0.0, 90.0);
            let mut hi = param_f64(cfg, "cpu", "high", 85.0, 10.0, 100.0);
            if hi <= lo {
                hi = lo + 1.0;
            }
            let idle = param_rgb(cfg, "cpu", "idle", BLUE_COOL);
            let busy = param_rgb(cfg, "cpu", "busy", BRAND_GOLD);
            let max_c = param_rgb(cfg, "cpu", "max", RED_HOT);
            let Some(load) = inputs.cpu_load else {
                return idle;
            };
            let t = (load - lo) / (hi - lo);
            gradient_stops(&[idle, busy, max_c], t)
        }
        "night" => {
            let day = param_rgb(cfg, "night", "day", BORDEAUX_DEFAULT);
            let night_c = param_rgb(cfg, "night", "night", [255, 138, 61]);
            let start_h = param_f64(cfg, "night", "start", 21.0, 0.0, 23.0).round() as i32;
            let end_h = param_f64(cfg, "night", "end", 7.0, 0.0, 23.0).round() as i32;
            let fade_m = param_f64(cfg, "night", "fade", 45.0, 0.0, 180.0);
            let level = param_f64(cfg, "night", "level", 0.35, 0.05, 1.0);
            let cur_m = (inputs.local_minutes_of_day % 1440) as f64;
            let s_m = (start_h * 60) as f64;
            let e_m = (end_h * 60) as f64;
            let span = (e_m - s_m).rem_euclid(1440.0);
            let pos = (cur_m - s_m).rem_euclid(1440.0);
            let k = if span <= 0.0 {
                0.0
            } else if pos <= span {
                if fade_m <= 0.0 {
                    1.0
                } else {
                    let entry = (pos / fade_m).min(1.0);
                    let exit = ((span - pos) / fade_m).min(1.0);
                    entry.min(exit)
                }
            } else {
                0.0
            };
            let base = blend_rgb(day, night_c, k);
            scale_rgb(base, 1.0 - (1.0 - level) * k)
        }
        "audio" => {
            let band = param_str(cfg, "audio", "band", "bass");
            let base = param_rgb(cfg, "audio", "base", [26, 10, 16]);
            let peak = param_rgb(cfg, "audio", "peak", BORDEAUX_DEFAULT);
            let gain = param_f64(cfg, "audio", "gain", 1.2, 0.2, 4.0);
            let raw = inputs.audio.unwrap_or_default().by_band(band);
            let lvl = (raw * gain).clamp(0.0, 1.0).powf(1.5);
            blend_rgb(base, peak, lvl)
        }
        "spectrum" => {
            let style = param_str(cfg, "spectrum", "style", "bands");
            let bass_c = param_rgb(cfg, "spectrum", "bass", RED_HOT);
            let mid_c = param_rgb(cfg, "spectrum", "mid", BRAND_GOLD);
            let treble_c = param_rgb(cfg, "spectrum", "treble", BLUE_COOL);
            let gain = param_f64(cfg, "spectrum", "gain", 1.2, 0.2, 4.0);
            let floor = param_f64(cfg, "spectrum", "floor", 0.08, 0.0, 0.6);
            let lv = inputs.audio.unwrap_or_default();
            let b = (lv.bass * gain).clamp(0.0, 1.0);
            let m = (lv.mid * gain).clamp(0.0, 1.0);
            let tr = (lv.treble * gain).clamp(0.0, 1.0);
            if style == "meter" {
                let loud = b.max(m).max(tr).powf(1.3);
                let col = gradient_stops(&[bass_c, mid_c, treble_c], loud);
                scale_rgb(col, floor + (1.0 - floor) * loud)
            } else {
                let sum = b + m + tr;
                if sum <= 1e-4 {
                    scale_rgb(bass_c, floor)
                } else {
                    let r = (bass_c[0] as f64 * b + mid_c[0] as f64 * m + treble_c[0] as f64 * tr)
                        / sum;
                    let g = (bass_c[1] as f64 * b + mid_c[1] as f64 * m + treble_c[1] as f64 * tr)
                        / sum;
                    let bl = (bass_c[2] as f64 * b + mid_c[2] as f64 * m + treble_c[2] as f64 * tr)
                        / sum;
                    let loud = b.max(m).max(tr).powf(1.5);
                    scale_rgb(
                        [r.round() as u8, g.round() as u8, bl.round() as u8],
                        floor + (1.0 - floor) * loud,
                    )
                }
            }
        }
        "ambient" => {
            let boost = param_f64(cfg, "ambient", "boost", 1.3, 1.0, 2.5);
            inputs
                .ambient
                .map(|c| boost_saturation(c, boost))
                .unwrap_or([0, 0, 0])
        }
        _ => parse_param_rgb(
            param_get(cfg, active, "colour").or_else(|| param_get(cfg, active, "colour1")),
            BORDEAUX_DEFAULT,
        ),
    }
}

/// Legacy signature preserved for existing unit/matrix callers.
pub fn evaluate_effect_rgb(cfg: &EffectsConfig, t_s: f64) -> [u8; 3] {
    evaluate_effect_rgb_with_inputs(cfg, &RgbInputs::default(), t_s)
}

#[derive(Debug, Default)]
pub struct NotificationMonitor {
    queue: Arc<Mutex<VecDeque<(std::time::Instant, String)>>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

const MAX_NOTIFICATION_AGE: std::time::Duration = std::time::Duration::from_secs(5);

impl NotificationMonitor {
    pub fn start_session_monitor() -> Self {
        Self::start_session_monitor_with_wake(None)
    }

    pub fn start_session_monitor_with_wake(wake_notify: Option<Arc<tokio::sync::Notify>>) -> Self {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let q_clone = Arc::clone(&queue);
        let task = tokio::spawn(async move {
            use futures_util::StreamExt;
            let Ok(conn) = zbus::Connection::session().await else {
                return;
            };
            let rule =
                "type='method_call',interface='org.freedesktop.Notifications',member='Notify'";
            let Ok(proxy) = zbus::Proxy::new(
                &conn,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus.Monitoring",
            )
            .await
            else {
                return;
            };
            if proxy
                .call_method("BecomeMonitor", &(vec![rule], 0u32))
                .await
                .is_err()
            {
                return;
            }
            let mut stream = zbus::MessageStream::from(&conn);
            while let Some(Ok(msg)) = stream.next().await {
                if msg.header().member().map(|m| m.as_str()) == Some("Notify") {
                    if let Ok((app_name, _, _, _, _, _, _, _)) = msg.body().deserialize::<(
                        String,
                        u32,
                        String,
                        String,
                        String,
                        Vec<String>,
                        std::collections::HashMap<String, zbus::OwnedVariant>,
                        i32,
                    )>() {
                        let now = std::time::Instant::now();
                        if let Ok(mut g) = q_clone.lock() {
                            while let Some((ts, _)) = g.front() {
                                if now.saturating_duration_since(*ts) > MAX_NOTIFICATION_AGE {
                                    g.pop_front();
                                } else {
                                    break;
                                }
                            }
                            if g.len() >= 16 {
                                g.pop_front();
                            }
                            g.push_back((now, app_name));
                        }
                        if let Some(wake) = &wake_notify {
                            wake.notify_one();
                        }
                    }
                }
            }
        });
        Self {
            queue,
            task: Some(task),
        }
    }

    pub fn push_at(&self, app_name: String, at: std::time::Instant) {
        if let Ok(mut g) = self.queue.lock() {
            if g.len() >= 16 {
                g.pop_front();
            }
            g.push_back((at, app_name));
        }
    }

    pub fn pop_matching(&self, allow_apps: &[String]) -> bool {
        self.pop_matching_at(allow_apps, std::time::Instant::now())
    }

    pub fn pop_matching_at(&self, allow_apps: &[String], now: std::time::Instant) -> bool {
        let Ok(mut g) = self.queue.lock() else {
            return false;
        };
        while let Some((ts, app)) = g.pop_front() {
            if now.saturating_duration_since(ts) > MAX_NOTIFICATION_AGE {
                continue;
            }
            if allow_apps.is_empty()
                || allow_apps
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(app.trim()))
            {
                return true;
            }
        }
        false
    }
}

impl Drop for NotificationMonitor {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}

pub struct RgbRunner {
    journal_path: PathBuf,
    last_written_rgb: Option<[u8; 3]>,
    last_written_effect: Option<String>,
    last_write_ts: f64,
    last_tick_ts: f64,
    active_dirty: bool,
    writes: u64,
    fail_count: u32,
    backoff_until: f64,
    last_bri_check_ts: f64,
    backlight_off: bool,
    last_theme_check_ts: f64,
    cached_theme_accent: Option<[u8; 3]>,
    temp_ema: Option<f64>,
    cpu_ema: Option<f64>,
    smoother: Smoother,
    saved_effect: Option<KbdEffect>,
    saved_static: Option<KbdEffect>,
    frames: VecDeque<KbdEffect>,
    audio_mon: Option<AudioMonitor>,
    ambient_mon: Option<AmbientMonitor>,
    notif_mon: Option<NotificationMonitor>,
    wake_notify: Option<Arc<tokio::sync::Notify>>,
    flash_until: f64,
    flash_started: f64,
    flash_dirty: bool,
    pub status: EffectsStatus,
}

impl RgbRunner {
    pub fn new(state_dir: &Path) -> Self {
        Self::new_with_wake(state_dir, None)
    }

    pub fn new_with_wake(state_dir: &Path, wake_notify: Option<Arc<tokio::sync::Notify>>) -> Self {
        Self {
            journal_path: state_dir.join("keyboard-effect-state.json"),
            last_written_rgb: None,
            last_written_effect: None,
            last_write_ts: -1000.0,
            last_tick_ts: -1000.0,
            active_dirty: false,
            writes: 0,
            fail_count: 0,
            backoff_until: 0.0,
            last_bri_check_ts: -1000.0,
            backlight_off: false,
            last_theme_check_ts: -1000.0,
            cached_theme_accent: None,
            temp_ema: None,
            cpu_ema: None,
            smoother: Smoother::default(),
            saved_effect: None,
            saved_static: None,
            frames: VecDeque::with_capacity(MAX_JOURNAL_FRAMES),
            audio_mon: None,
            ambient_mon: None,
            notif_mon: None,
            wake_notify,
            flash_until: 0.0,
            flash_started: 0.0,
            flash_dirty: false,
            status: EffectsStatus::default(),
        }
    }

    pub fn journal_path(&self) -> &Path {
        &self.journal_path
    }

    pub fn invalidate_cache(&mut self) {
        self.last_written_rgb = None;
        self.last_write_ts = -1000.0;
        self.fail_count = 0;
        self.backoff_until = 0.0;
        self.last_bri_check_ts = -1000.0;
    }

    pub fn refresh_brightness_next_tick(&mut self) {
        self.last_bri_check_ts = -1000.0;
    }

    pub fn trigger_notification_flash(&mut self, cfg: &EffectsConfig, now_s: f64) {
        let total_s = (cfg.notifications.duration_ms.clamp(200, 5000) as f64) / 1000.0;
        self.flash_started = now_s;
        self.flash_until = now_s + total_s;
        self.flash_dirty = true;
    }

    pub fn is_flash_active(&self, now_s: f64) -> bool {
        now_s < self.flash_until
    }

    pub fn needs_flash_step(&self, now_s: f64) -> bool {
        self.is_flash_active(now_s) || self.flash_dirty
    }

    pub fn status(&self) -> &EffectsStatus {
        &self.status
    }

    pub fn last_written_rgb(&self) -> Option<[u8; 3]> {
        self.last_written_rgb
    }

    pub fn needs_retry(&self, now_s: f64) -> bool {
        self.fail_count > 0 && now_s >= self.backoff_until
    }

    pub fn saved_effect(&self) -> Option<&KbdEffect> {
        self.saved_effect.as_ref()
    }

    pub fn set_saved_effect(&mut self, eff: KbdEffect) {
        if self.saved_effect.is_some() {
            self.saved_effect = Some(eff.clone());
            self.saved_static = Some(eff);
        }
    }

    pub fn mark_started(&self, active_effect: &str, saved: Option<KbdEffect>) -> bool {
        let state = KbdRecoveryState {
            version: 1,
            active_effect: active_effect.to_string(),
            saved_effect: saved,
            saved_static: self.saved_static.clone(),
            frames: self.frames.iter().cloned().collect(),
            dirty: true,
        };
        write_json_atomic(&self.journal_path, &state, true).is_ok()
    }

    fn write_journal(&self, active_effect: &str) {
        let state = KbdRecoveryState {
            version: 1,
            active_effect: active_effect.to_string(),
            saved_effect: self.saved_effect.clone(),
            saved_static: self.saved_static.clone(),
            frames: self.frames.iter().cloned().collect(),
            dirty: true,
        };
        let _ = write_json_atomic(&self.journal_path, &state, true);
    }

    pub async fn recover_if_dirty(&self, dbus: &dyn DbusTransport) -> bool {
        let legacy_cfg_journal = config_dir().join("keyboard-effect-state.json");
        let path_to_read = if self.journal_path.exists() {
            &self.journal_path
        } else if legacy_cfg_journal.exists() {
            &legacy_cfg_journal
        } else {
            return false;
        };
        let Ok(raw) = fs::read_to_string(path_to_read) else {
            return false;
        };
        let Ok(st) = serde_json::from_str::<KbdRecoveryState>(&raw) else {
            let _ = fs::remove_file(path_to_read);
            return false;
        };
        if st.dirty {
            // Distinguish verified manual user takeover from D-Bus read unavailability.
            let user_took_over = if !st.frames.is_empty() {
                match dbus.get_kbd_rgb().await {
                    Ok(live) => !st.frames.contains(&live.mode_data),
                    Err(_) => return false,
                }
            } else {
                false
            };
            let mut all_ok = true;
            if !user_took_over {
                if let Some(s0) = st.saved_static {
                    if dbus.set_kbd_effect(&s0).await.is_err() {
                        all_ok = false;
                    }
                }
                if all_ok {
                    if let Some(eff) = st.saved_effect {
                        if dbus.set_kbd_effect(&eff).await.is_err() {
                            all_ok = false;
                        }
                    }
                }
            }
            if all_ok {
                let _ = fs::remove_file(path_to_read);
                return true;
            }
            return false;
        }
        false
    }

    async fn restore_saved(&mut self, dbus: &dyn DbusTransport) {
        self.audio_mon = None;
        self.ambient_mon = None;
        let mut restore_ok = true;
        if self.writes > 0 {
            if let Some(ref s0) = self.saved_static {
                if dbus.set_kbd_effect(s0).await.is_err() {
                    restore_ok = false;
                }
            }
            if restore_ok {
                if let Some(ref eff) = self.saved_effect {
                    if dbus.set_kbd_effect(eff).await.is_err() {
                        restore_ok = false;
                    }
                }
            }
        }
        if restore_ok {
            self.saved_static = None;
            self.saved_effect = None;
            self.frames.clear();
            self.writes = 0;
            self.last_written_rgb = None;
            self.last_written_effect = None;
            self.smoother.reset();
            let _ = fs::remove_file(&self.journal_path);
            self.active_dirty = false;
            self.status = EffectsStatus::default();
        } else {
            let active_name = self.status.effect.as_deref().unwrap_or("off").to_string();
            self.write_journal(&active_name);
            self.status.running = false;
            self.status.error =
                Some("Couldn't restore previous keyboard lighting; recovery journal kept.".into());
        }
    }

    fn sync_monitors(&mut self, cfg: &EffectsConfig, allow_spawn: bool) {
        if !allow_spawn {
            return;
        }
        let active = cfg.active.as_deref().unwrap_or("off");
        if matches!(active, "audio" | "spectrum") {
            if self.audio_mon.is_none() {
                self.audio_mon = Some(AudioMonitor::start());
            }
        } else {
            self.audio_mon = None;
        }
        if active == "ambient" {
            if self.ambient_mon.is_none() {
                self.ambient_mon = Some(AmbientMonitor::start(None));
            }
        } else {
            self.ambient_mon = None;
        }
        if cfg.notifications.enabled {
            if self.notif_mon.is_none() {
                self.notif_mon = Some(NotificationMonitor::start_session_monitor_with_wake(
                    self.wake_notify.clone(),
                ));
            }
        } else {
            self.notif_mon = None;
        }
    }

    pub async fn step_with_inputs(
        &mut self,
        cfg: &EffectsConfig,
        dbus: &dyn DbusTransport,
        sysfs: Option<&SysfsBackend>,
        base_inputs: &RgbInputs,
        now_s: f64,
        allow_subproc_monitors: bool,
    ) -> Option<[u8; 3]> {
        self.sync_monitors(cfg, allow_subproc_monitors);
        if cfg.notifications.enabled {
            if let Some(nm) = &self.notif_mon {
                if nm.pop_matching(&cfg.notifications.apps) {
                    self.trigger_notification_flash(cfg, now_s);
                }
            }
        }
        let flash_active = self.is_flash_active(now_s);
        let active_opt = cfg
            .active
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "off");

        if active_opt.is_none() && !flash_active {
            if self.active_dirty {
                self.restore_saved(dbus).await;
            } else {
                self.status = EffectsStatus::default();
                self.writes = 0;
                self.last_written_rgb = None;
                self.last_written_effect = None;
                self.smoother.reset();
            }
            if !self.active_dirty {
                self.flash_dirty = false;
            }
            return None;
        }

        let active_name = active_opt.unwrap_or("notifications");
        if self.fail_count > 0 && now_s < self.backoff_until {
            return None;
        }

        // Check keyboard backlight every 2s so off-backlight stops needless Aura writes.
        // Prefer local sysfs (~10µs) before falling back to D-Bus to avoid contending with asusd.
        if (now_s - self.last_bri_check_ts) >= 2.0 {
            self.last_bri_check_ts = now_s;
            let bri = match sysfs.and_then(|s| s.get_kbd_brightness().ok().map(|x| x.0)) {
                Some(b) => Some(b),
                None => dbus.get_kbd_brightness().await.ok().map(|x| x.0),
            };
            let was_off = self.backlight_off;
            self.backlight_off = bri == Some(0);
            if was_off && !self.backlight_off {
                // Ensure waking backlight from 0 re-applies the active RGB state immediately.
                self.last_written_rgb = None;
            }
        }
        if self.backlight_off {
            if !flash_active {
                self.flash_dirty = false;
                self.last_written_rgb = None;
            }
            self.status.running = true;
            self.status.effect = Some(active_name.to_string());
            self.status.error = None;
            self.status.backlight_off = true;
            return None;
        }
        self.status.backlight_off = false;

        let mut inputs = base_inputs.clone();
        if active_name == "accent" && (now_s - self.last_theme_check_ts) >= 10.0 {
            self.last_theme_check_ts = now_s;
            self.cached_theme_accent = inputs.theme_accent.or_else(read_bordeaux_theme_accent);
        }
        if inputs.theme_accent.is_none() {
            inputs.theme_accent = self.cached_theme_accent;
        }
        if let Some(am) = &self.audio_mon {
            let (lv, wait) = am.snapshot();
            inputs.audio = Some(lv);
            if matches!(active_name, "audio" | "spectrum") {
                self.status.waiting = wait;
            }
        }
        if let Some(amb) = &self.ambient_mon {
            let (rgb_opt, wait) = amb.snapshot();
            if inputs.ambient.is_none() {
                inputs.ambient = rgb_opt;
            }
            if active_name == "ambient" {
                self.status.waiting = wait;
            }
        }

        let dt_s = if self.last_tick_ts < 0.0 {
            0.05
        } else {
            (now_s - self.last_tick_ts).clamp(0.0, 2.0)
        };
        self.last_tick_ts = now_s;

        // Smooth CPU / temperature readings like Python's TemperatureEffect/CpuLoadEffect.
        if active_name == "temperature" {
            let cur = match param_str(cfg, "temperature", "source", "max") {
                "cpu" => inputs.cpu_temp_c,
                "gpu" => inputs.gpu_temp_c,
                _ => match (inputs.cpu_temp_c, inputs.gpu_temp_c) {
                    (Some(c), Some(g)) => Some(c.max(g)),
                    (c, g) => c.or(g),
                },
            };
            if let Some(v) = cur {
                let k = 1.0 - (-dt_s / 1.5).exp();
                let smoothed = match self.temp_ema {
                    Some(prev) => prev + (v - prev) * k,
                    None => v,
                };
                self.temp_ema = Some(smoothed);
                inputs.cpu_temp_c = Some(smoothed);
                inputs.gpu_temp_c = Some(smoothed);
            }
        } else if active_name == "cpu" {
            if let Some(v) = inputs.cpu_load {
                let k = 1.0 - (-dt_s / 1.0).exp();
                let smoothed = match self.cpu_ema {
                    Some(prev) => prev + (v - prev) * k,
                    None => v,
                };
                self.cpu_ema = Some(smoothed);
                inputs.cpu_load = Some(smoothed);
            }
        }

        let raw_rgb = if flash_active {
            let flash_col = parse_param_rgb(
                Some(&Value::String(cfg.notifications.colour.clone())),
                [255, 255, 255],
            );
            let total_s = (cfg.notifications.duration_ms.clamp(200, 5000) as f64) / 1000.0;
            let flashes = cfg.notifications.flashes.clamp(1, 6) as f64;
            let phase = ((now_s - self.flash_started) / total_s).clamp(0.0, 1.0) * flashes;
            let amp = (std::f64::consts::PI * phase.fract()).sin().max(0.0);
            // Keep a minimum brightness floor so frame 0/flash troughs never turn LEDs black.
            let level = 0.18 + 0.82 * amp;
            scale_rgb(flash_col, level)
        } else {
            evaluate_effect_rgb_with_inputs(cfg, &inputs, now_s)
        };

        let rgb = if flash_active || !is_animated_effect(cfg) {
            raw_rgb
        } else {
            self.smoother.step(raw_rgb, dt_s, cfg.smoothing_s)
        };

        let animated = flash_active || is_animated_effect(cfg);
        let min_dt = 1.0 / cfg.max_write_hz.clamp(0.5, FRAME_HZ);
        if animated
            && (now_s - self.last_write_ts) < min_dt
            && self.last_written_effect.as_deref() == Some(active_name)
        {
            return None;
        }
        if let Some(prev) = self.last_written_rgb {
            if !animated && prev == rgb && self.last_written_effect.as_deref() == Some(active_name)
            {
                self.flash_dirty = false;
                return None;
            }
            if animated
                && rgb_distance(prev, rgb) < 4.0
                && (now_s - self.last_write_ts) < 5.0
                && self.last_written_effect.as_deref() == Some(active_name)
            {
                return None;
            }
        }

        let eff = KbdEffect {
            mode: 0,
            zone: 0,
            colour1: rgb,
            colour2: [0, 0, 0],
            speed: 1,
            direction: 0,
        };
        // Phase 2 standalone: when kbd_rgb_mode is directly writable (e.g. via 99-asusius.rules),
        // write sysfs first for sub-millisecond latency without asusd D-Bus lock contention.
        if let Some(s) = sysfs.filter(|s| !s.is_fake() && s.is_kbd_rgb_mode_writable()) {
            if s.set_kbd_effect_sysfs(&eff, false).is_ok() {
                self.fail_count = 0;
                self.backoff_until = 0.0;
                self.writes += 1;
                self.last_written_rgb = Some(rgb);
                self.last_written_effect = Some(active_name.to_string());
                self.last_write_ts = now_s;
                self.flash_dirty = flash_active;
                self.status = EffectsStatus {
                    running: true,
                    effect: Some(active_name.to_string()),
                    rgb: Some(rgb_to_hex(rgb)),
                    error: None,
                    waiting: self.status.waiting.clone(),
                    is_override: false,
                    backlight_off: false,
                };
                return Some(rgb);
            }
        }
        if !self.active_dirty {
            let live = match dbus.get_kbd_rgb().await {
                Ok(l) => l,
                Err(e) => {
                    if let Some(s) = sysfs.filter(|s| s.has_kbd_rgb_sysfs()) {
                        match s.set_kbd_effect_sysfs(&eff, false) {
                            Ok(()) => {
                                self.fail_count = 0;
                                self.backoff_until = 0.0;
                                self.writes += 1;
                                self.last_written_rgb = Some(rgb);
                                self.last_written_effect = Some(active_name.to_string());
                                self.last_write_ts = now_s;
                                self.flash_dirty = flash_active;
                                self.status = EffectsStatus {
                                    running: true,
                                    effect: Some(active_name.to_string()),
                                    rgb: Some(rgb_to_hex(rgb)),
                                    error: None,
                                    waiting: self.status.waiting.clone(),
                                    is_override: false,
                                    backlight_off: false,
                                };
                                return Some(rgb);
                            }
                            Err(asusius_core::AsusiusError::PrivilegeRequired(_)) => {
                                self.fail_count = self.fail_count.saturating_add(1);
                                let pause = (2.0 * self.fail_count as f64).min(30.0);
                                self.backoff_until = now_s + pause;
                                self.status = EffectsStatus {
                                    running: true,
                                    effect: Some(active_name.to_string()),
                                    rgb: self.last_written_rgb.map(rgb_to_hex),
                                    error: Some(
                                        "Keyboard RGB requires asusd or writable kbd_rgb_mode (root-only sysfs under NoNewPrivileges)"
                                            .into(),
                                    ),
                                    waiting: self.status.waiting.clone(),
                                    is_override: false,
                                    backlight_off: false,
                                };
                                return None;
                            }
                            Err(sys_err) => {
                                self.fail_count = self.fail_count.saturating_add(1);
                                let pause = (2.0 * self.fail_count as f64).min(30.0);
                                self.backoff_until = now_s + pause;
                                self.status = EffectsStatus {
                                    running: true,
                                    effect: Some(active_name.to_string()),
                                    rgb: self.last_written_rgb.map(rgb_to_hex),
                                    error: Some(format!(
                                        "Couldn't apply keyboard RGB via sysfs: {sys_err}"
                                    )),
                                    waiting: self.status.waiting.clone(),
                                    is_override: false,
                                    backlight_off: false,
                                };
                                return None;
                            }
                        }
                    }
                    if let Some(s) = sysfs.filter(|s| s.is_hid_aura_writable()) {
                        match s.set_kbd_effect_hid(&eff, false) {
                            Ok(()) => {
                                self.fail_count = 0;
                                self.backoff_until = 0.0;
                                self.writes += 1;
                                self.last_written_rgb = Some(rgb);
                                self.last_written_effect = Some(active_name.to_string());
                                self.last_write_ts = now_s;
                                self.flash_dirty = flash_active;
                                self.status = EffectsStatus {
                                    running: true,
                                    effect: Some(active_name.to_string()),
                                    rgb: Some(rgb_to_hex(rgb)),
                                    error: None,
                                    waiting: self.status.waiting.clone(),
                                    is_override: false,
                                    backlight_off: false,
                                };
                                return Some(rgb);
                            }
                            Err(hid_err) => {
                                self.fail_count = self.fail_count.saturating_add(1);
                                let pause = (2.0 * self.fail_count as f64).min(30.0);
                                self.backoff_until = now_s + pause;
                                self.status = EffectsStatus {
                                    running: true,
                                    effect: Some(active_name.to_string()),
                                    rgb: self.last_written_rgb.map(rgb_to_hex),
                                    error: Some(format!(
                                        "Couldn't apply keyboard RGB via hidraw: {hid_err}"
                                    )),
                                    waiting: self.status.waiting.clone(),
                                    is_override: false,
                                    backlight_off: false,
                                };
                                return None;
                            }
                        }
                    }
                    self.fail_count = self.fail_count.saturating_add(1);
                    let pause = (2.0 * self.fail_count as f64).min(30.0);
                    self.backoff_until = now_s + pause;
                    self.status = EffectsStatus {
                        running: true,
                        effect: Some(active_name.to_string()),
                        rgb: self.last_written_rgb.map(rgb_to_hex),
                        error: Some(format!("Couldn't read prior keyboard lighting: {e}")),
                        waiting: self.status.waiting.clone(),
                        is_override: false,
                        backlight_off: false,
                    };
                    return None;
                }
            };
            self.saved_static = live.builtins.get(&0).cloned();
            self.saved_effect = Some(live.mode_data);
            if self.frames.len() >= MAX_JOURNAL_FRAMES {
                self.frames.pop_front();
            }
            self.frames.push_back(eff.clone());
            if !self.mark_started(active_name, self.saved_effect.clone()) {
                self.frames.pop_back();
                self.saved_static = None;
                self.saved_effect = None;
                self.fail_count = self.fail_count.saturating_add(1);
                let pause = (2.0 * self.fail_count as f64).min(30.0);
                self.backoff_until = now_s + pause;
                self.status = EffectsStatus {
                    running: true,
                    effect: Some(active_name.to_string()),
                    rgb: self.last_written_rgb.map(rgb_to_hex),
                    error: Some(
                        "Couldn't save keyboard recovery journal. Effect not started.".into(),
                    ),
                    waiting: self.status.waiting.clone(),
                    is_override: false,
                    backlight_off: false,
                };
                return None;
            }
            self.active_dirty = true;
        } else {
            if self.frames.len() >= MAX_JOURNAL_FRAMES {
                self.frames.pop_front();
            }
            self.frames.push_back(eff.clone());
            if (self.writes & 7) == 0 {
                self.write_journal(active_name);
            }
        }

        match dbus.set_kbd_effect(&eff).await {
            Ok(()) => {
                self.fail_count = 0;
                self.backoff_until = 0.0;
                self.writes += 1;
                self.last_written_rgb = Some(rgb);
                self.last_written_effect = Some(active_name.to_string());
                self.last_write_ts = now_s;
                self.flash_dirty = flash_active;
                self.status = EffectsStatus {
                    running: true,
                    effect: Some(active_name.to_string()),
                    rgb: Some(rgb_to_hex(rgb)),
                    error: None,
                    waiting: self.status.waiting.clone(),
                    is_override: false,
                    backlight_off: false,
                };
                Some(rgb)
            }
            Err(e) => {
                if matches!(e, asusius_core::AsusiusError::BackendUnavailable(_)) {
                    if let Some(s) = sysfs.filter(|s| s.has_kbd_rgb_sysfs()) {
                        if s.set_kbd_effect_sysfs(&eff, false).is_ok() {
                            self.fail_count = 0;
                            self.backoff_until = 0.0;
                            self.writes += 1;
                            self.last_written_rgb = Some(rgb);
                            self.last_written_effect = Some(active_name.to_string());
                            self.last_write_ts = now_s;
                            self.flash_dirty = flash_active;
                            self.status = EffectsStatus {
                                running: true,
                                effect: Some(active_name.to_string()),
                                rgb: Some(rgb_to_hex(rgb)),
                                error: None,
                                waiting: self.status.waiting.clone(),
                                is_override: false,
                                backlight_off: false,
                            };
                            return Some(rgb);
                        }
                    }
                    if let Some(s) = sysfs.filter(|s| s.is_hid_aura_writable()) {
                        if s.set_kbd_effect_hid(&eff, false).is_ok() {
                            self.fail_count = 0;
                            self.backoff_until = 0.0;
                            self.writes += 1;
                            self.last_written_rgb = Some(rgb);
                            self.last_written_effect = Some(active_name.to_string());
                            self.last_write_ts = now_s;
                            self.flash_dirty = flash_active;
                            self.status = EffectsStatus {
                                running: true,
                                effect: Some(active_name.to_string()),
                                rgb: Some(rgb_to_hex(rgb)),
                                error: None,
                                waiting: self.status.waiting.clone(),
                                is_override: false,
                                backlight_off: false,
                            };
                            return Some(rgb);
                        }
                    }
                }
                self.fail_count = self.fail_count.saturating_add(1);
                let pause = (2.0 * self.fail_count as f64).min(30.0);
                self.backoff_until = now_s + pause;
                let msg = e.to_string();
                eprintln!("asusiusd: rgb write failed ({msg}); backing off {pause:.0}s");
                self.status = EffectsStatus {
                    running: true,
                    effect: Some(active_name.to_string()),
                    rgb: self.last_written_rgb.map(rgb_to_hex),
                    error: Some(msg),
                    waiting: self.status.waiting.clone(),
                    is_override: false,
                    backlight_off: false,
                };
                None
            }
        }
    }

    pub async fn step(
        &mut self,
        cfg: &EffectsConfig,
        dbus: &dyn DbusTransport,
        now_s: f64,
    ) -> Option<[u8; 3]> {
        self.step_with_inputs(cfg, dbus, None, &RgbInputs::default(), now_s, false)
            .await
    }

    pub async fn shutdown_and_restore(&mut self, dbus: &dyn DbusTransport) {
        self.notif_mon = None;
        if self.active_dirty {
            self.restore_saved(dbus).await;
        } else {
            self.audio_mon = None;
            self.ambient_mon = None;
            let _ = fs::remove_file(&self.journal_path);
            self.status = EffectsStatus::default();
        }
    }

    pub fn shutdown_clean(&mut self) {
        self.audio_mon = None;
        self.ambient_mon = None;
        self.notif_mon = None;
        self.active_dirty = false;
        let _ = fs::remove_file(&self.journal_path);
        self.status = EffectsStatus::default();
    }
}

pub fn daemon_state_fallback_dir() -> PathBuf {
    state_dir()
}

#[cfg(test)]
mod tests {
    use super::*;
    use asusius_sys::dbus::MockDbusTransport;
    use tempfile::tempdir;

    #[test]
    fn notification_monitor_drops_stale_entries_and_matches_fresh_ones() {
        let nm = NotificationMonitor::default();
        let now = std::time::Instant::now();
        nm.push_at(
            "notify-send".into(),
            now - MAX_NOTIFICATION_AGE - std::time::Duration::from_secs(1),
        );
        assert!(
            !nm.pop_matching_at(&[], now),
            "stale notification >5s old must not fire on delayed wake"
        );

        nm.push_at("Slack".into(), now - std::time::Duration::from_secs(1));
        assert!(nm.pop_matching_at(&[], now));
    }

    #[tokio::test]
    async fn notification_flash_never_writes_black_and_restores_static_profile_colour() {
        let td = tempdir().unwrap();
        let mut runner = RgbRunner::new(td.path());
        let dbus = MockDbusTransport::default();
        let cfg = EffectsConfig {
            active: Some("profile".into()),
            ..Default::default()
        };
        let inputs = RgbInputs {
            profile: Some(Profile::Quiet),
            ..Default::default()
        };

        // Initial static profile apply -> Quiet blue [47, 111, 223].
        let c0 = runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 100.0, false)
            .await;
        assert_eq!(c0, Some(BLUE_COOL));
        assert!(!runner.needs_flash_step(100.0));

        // Trigger flash at 105.0s; step at exact flash start (phase == 0) must NOT write [0,0,0].
        runner.trigger_notification_flash(&cfg, 105.0);
        assert!(runner.needs_flash_step(105.0));
        let f0 = runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 105.0, false)
            .await
            .unwrap();
        assert_ne!(f0, [0, 0, 0], "flash frame 0 must keep visibility floor");
        assert_ne!(
            dbus.get_kbd_rgb().await.unwrap().mode_data.colour1,
            [0, 0, 0]
        );

        // After flash_until (105.9s) passes, needs_flash_step remains true until restored!
        assert!(runner.needs_flash_step(106.5));
        let restored = runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 106.5, false)
            .await;
        assert_eq!(restored, Some(BLUE_COOL));
        assert_eq!(
            dbus.get_kbd_rgb().await.unwrap().mode_data.colour1,
            BLUE_COOL
        );
        assert!(!runner.needs_flash_step(106.5));
    }

    #[tokio::test]
    async fn notification_flash_with_off_effect_restores_saved_lighting_and_clears_dirty() {
        let td = tempdir().unwrap();
        let mut runner = RgbRunner::new(td.path());
        let dbus = MockDbusTransport::default();
        let orig = KbdEffect {
            mode: 0,
            zone: 0,
            colour1: [12, 34, 56],
            colour2: [0, 0, 0],
            speed: 1,
            direction: 0,
        };
        dbus.set_kbd_effect(&orig).await.unwrap();

        let cfg = EffectsConfig {
            active: Some("off".into()),
            ..Default::default()
        };
        runner.trigger_notification_flash(&cfg, 200.0);
        let f0 = runner
            .step_with_inputs(&cfg, &dbus, None, &RgbInputs::default(), 200.1, false)
            .await;
        assert!(f0.is_some());
        assert!(runner.needs_flash_step(201.5));

        let after = runner
            .step_with_inputs(&cfg, &dbus, None, &RgbInputs::default(), 201.5, false)
            .await;
        assert_eq!(after, None);
        assert!(!runner.needs_flash_step(201.5));
        assert_eq!(dbus.get_kbd_rgb().await.unwrap().mode_data, orig);
    }

    #[tokio::test]
    async fn backlight_waking_from_zero_rewrites_active_static_colour() {
        let td = tempdir().unwrap();
        let mut runner = RgbRunner::new(td.path());
        let dbus = MockDbusTransport::default();
        *dbus.kbd_brightness.lock().unwrap() = (3, 3);
        let cfg = EffectsConfig {
            active: Some("profile".into()),
            ..Default::default()
        };
        let inputs = RgbInputs {
            profile: Some(Profile::Quiet),
            ..Default::default()
        };

        assert_eq!(
            runner
                .step_with_inputs(&cfg, &dbus, None, &inputs, 10.0, false)
                .await,
            Some(BLUE_COOL)
        );
        // Backlight drops to 0 at 13.0s
        *dbus.kbd_brightness.lock().unwrap() = (0, 3);
        assert_eq!(
            runner
                .step_with_inputs(&cfg, &dbus, None, &inputs, 13.0, false)
                .await,
            None
        );
        assert!(runner.status().backlight_off);

        // Hardware colour externally wiped while off; brightness returns at 16.0s -> re-applies!
        dbus.set_kbd_effect(&KbdEffect::default()).await.unwrap();
        *dbus.kbd_brightness.lock().unwrap() = (2, 3);
        assert_eq!(
            runner
                .step_with_inputs(&cfg, &dbus, None, &inputs, 16.0, false)
                .await,
            Some(BLUE_COOL)
        );
        assert_eq!(
            dbus.get_kbd_rgb().await.unwrap().mode_data.colour1,
            BLUE_COOL
        );
    }

    #[tokio::test]
    async fn hidraw_aura_fallback_applies_effect_without_asusd_or_kbd_rgb_mode() {
        let td = tempdir().unwrap();
        let root = td.path();
        let led_dir = root.join("sys/class/leds/asus::kbd_backlight");
        fs::create_dir_all(&led_dir).unwrap();
        fs::write(led_dir.join("brightness"), "3\n").unwrap();
        fs::write(led_dir.join("max_brightness"), "3\n").unwrap();

        let dev_dir = root.join("sys/class/hidraw/hidraw0/device");
        fs::create_dir_all(&dev_dir).unwrap();
        fs::write(
            dev_dir.join("uevent"),
            "HID_ID=0003:00000B05:00001970\nHID_NAME=ASUSTeK Aura\nHID_PHYS=usb-0/input0\n",
        )
        .unwrap();
        // Usage Page 0xFF31, Report ID 0x5A, Output (0x91 0x02)
        fs::write(
            dev_dir.join("report_descriptor"),
            [0x06, 0x31, 0xFF, 0x85, 0x5A, 0x91, 0x02],
        )
        .unwrap();
        let hid_dev = root.join("dev/hidraw0");
        fs::create_dir_all(hid_dev.parent().unwrap()).unwrap();
        fs::write(&hid_dev, []).unwrap();

        struct NoAsusdKbd(MockDbusTransport);
        impl DbusTransport for NoAsusdKbd {
            fn name_has_owner<'a>(
                &'a self,
                n: &'a str,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<bool>> {
                self.0.name_has_owner(n)
            }
            fn get_profile<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<(Profile, String)>>
            {
                self.0.get_profile()
            }
            fn set_profile<'a>(
                &'a self,
                p: Profile,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<String>> {
                self.0.set_profile(p)
            }
            fn get_battery_threshold<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<i64>> {
                self.0.get_battery_threshold()
            }
            fn set_battery_threshold<'a>(
                &'a self,
                p: i64,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
                self.0.set_battery_threshold(p)
            }
            fn get_gpu_status<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<
                'a,
                asusius_core::Result<asusius_core::models::GpuStatus>,
            > {
                self.0.get_gpu_status()
            }
            fn set_gpu_mode<'a>(
                &'a self,
                m: asusius_core::models::GpuMode,
            ) -> asusius_sys::dbus::BoxFuture<
                'a,
                asusius_core::Result<asusius_core::models::GpuAction>,
            > {
                self.0.set_gpu_mode(m)
            }
            fn get_kbd_rgb<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<
                'a,
                asusius_core::Result<asusius_core::models::KbdRgbState>,
            > {
                Box::pin(async {
                    Err(asusius_core::AsusiusError::BackendUnavailable(
                        "asusd not running".into(),
                    ))
                })
            }
            fn set_kbd_effect<'a>(
                &'a self,
                _e: &'a KbdEffect,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
                Box::pin(async {
                    Err(asusius_core::AsusiusError::BackendUnavailable(
                        "asusd not running".into(),
                    ))
                })
            }
            fn get_kbd_brightness<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<(u32, u32)>> {
                self.0.get_kbd_brightness()
            }
            fn set_kbd_brightness<'a>(
                &'a self,
                l: u32,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
                self.0.set_kbd_brightness(l)
            }
            fn is_metered<'a>(
                &'a self,
            ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<bool>> {
                self.0.is_metered()
            }
        }

        let sysfs = SysfsBackend::with_root(root);
        let dbus = NoAsusdKbd(MockDbusTransport::default());

        let mut runner = RgbRunner::new(td.path());
        let cfg = EffectsConfig {
            active: Some("profile".into()),
            ..Default::default()
        };
        let inputs = RgbInputs {
            profile: Some(Profile::Quiet),
            ..Default::default()
        };

        let applied = runner
            .step_with_inputs(&cfg, &dbus, Some(&sysfs), &inputs, 10.0, false)
            .await;
        assert_eq!(applied, Some(BLUE_COOL));
        let written = fs::read(&hid_dev).unwrap();
        assert_eq!(written.len(), asusius_sys::hid::AURA_REPORT_LEN * 2);
        assert_eq!(&written[0..2], &[0x5A, 0xB3]);
        assert_eq!(&written[4..7], &BLUE_COOL);
        assert_eq!(
            &written[asusius_sys::hid::AURA_REPORT_LEN..asusius_sys::hid::AURA_REPORT_LEN + 2],
            &[0x5A, 0xB5]
        );
    }

    #[test]
    fn parse_param_rgb_handles_6byte_non_ascii_without_panic() {
        let fb = [1, 2, 3];
        assert_eq!(parse_param_rgb(Some(&serde_json::json!("日本語")), fb), fb);
        assert_eq!(parse_param_rgb(Some(&serde_json::json!("ééé")), fb), fb);
        assert_eq!(
            parse_param_rgb(Some(&serde_json::json!("#1a2B3c")), fb),
            [0x1a, 0x2b, 0x3c]
        );
    }
}
