// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use asusius_core::config::{write_json_atomic, EffectsConfig};
use asusius_core::models::KbdEffect;
use asusius_sys::dbus::DbusTransport;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const FRAME_HZ: f64 = 60.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbdRecoveryState {
    pub version: u32,
    pub active_effect: String,
    pub saved_effect: Option<KbdEffect>,
    pub dirty: bool,
}

pub fn blend_rgb(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] {
    let f = t.clamp(0.0, 1.0);
    [
        (a[0] as f64 + (b[0] as f64 - a[0] as f64) * f).round() as u8,
        (a[1] as f64 + (b[1] as f64 - a[1] as f64) * f).round() as u8,
        (a[2] as f64 + (b[2] as f64 - a[2] as f64) * f).round() as u8,
    ]
}

pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> [u8; 3] {
    let h = ((h % 1.0) + 1.0) % 1.0;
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
        if s.len() == 6 {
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

/// Evaluate software RGB effect colour at time `t_s`.
pub fn evaluate_effect_rgb(cfg: &EffectsConfig, t_s: f64) -> [u8; 3] {
    let speed = cfg
        .params
        .get("speed")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0)
        .clamp(0.1, 10.0);
    let c1 = parse_param_rgb(cfg.params.get("colour1"), [142, 42, 68]);
    let c2 = parse_param_rgb(cfg.params.get("colour2"), [16, 64, 128]);
    let phase = (t_s * speed * 0.5) % 1.0;
    match cfg.active.as_deref().unwrap_or("off") {
        "static" => c1,
        "breathe" | "pulse" => {
            let tri = 0.5 - 0.5 * (phase * std::f64::consts::TAU).cos();
            blend_rgb(c1, c2, tri)
        }
        "rainbow" | "cycle" => hsv_to_rgb(phase, 1.0, 1.0),
        "candle" | "ember" => {
            let flicker = 0.72 + 0.28 * (t_s * speed * 7.3).sin().abs();
            blend_rgb(c2, c1, flicker)
        }
        _ => c1,
    }
}

pub struct RgbRunner {
    journal_path: PathBuf,
    last_written_rgb: Option<[u8; 3]>,
    last_write_ts: f64,
    active_dirty: bool,
}

impl RgbRunner {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            journal_path: state_dir.join("keyboard-effect-state.json"),
            last_written_rgb: None,
            last_write_ts: -1000.0,
            active_dirty: false,
        }
    }

    pub fn journal_path(&self) -> &Path {
        &self.journal_path
    }

    pub fn mark_started(&self, active_effect: &str, saved: Option<KbdEffect>) -> bool {
        let state = KbdRecoveryState {
            version: 1,
            active_effect: active_effect.to_string(),
            saved_effect: saved,
            dirty: true,
        };
        write_json_atomic(&self.journal_path, &state, false).is_ok()
    }

    pub async fn recover_if_dirty(&self, dbus: &dyn DbusTransport) -> bool {
        let Ok(raw) = fs::read_to_string(&self.journal_path) else {
            return false;
        };
        let Ok(st) = serde_json::from_str::<KbdRecoveryState>(&raw) else {
            let _ = fs::remove_file(&self.journal_path);
            return false;
        };
        if st.dirty {
            if let Some(eff) = st.saved_effect {
                let _ = dbus.set_kbd_effect(&eff).await;
            }
            let _ = fs::remove_file(&self.journal_path);
            return true;
        }
        false
    }

    pub async fn step(
        &mut self,
        cfg: &EffectsConfig,
        dbus: &dyn DbusTransport,
        now_s: f64,
    ) -> Option<[u8; 3]> {
        let Some(active_name) = cfg
            .active
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "off")
        else {
            if self.active_dirty {
                let _ = fs::remove_file(&self.journal_path);
                self.active_dirty = false;
            }
            return None;
        };
        let min_dt = 1.0 / cfg.max_write_hz.clamp(0.5, FRAME_HZ);
        if (now_s - self.last_write_ts) < min_dt {
            return None;
        }
        let rgb = evaluate_effect_rgb(cfg, now_s);
        if self.last_written_rgb == Some(rgb) && active_name == "static" {
            return None;
        }
        if !self.active_dirty {
            self.active_dirty = self.mark_started(active_name, None);
        }
        let eff = KbdEffect {
            mode: 0,
            zone: 0,
            colour1: rgb,
            colour2: [0, 0, 0],
            speed: 1,
            direction: 0,
        };
        if dbus.set_kbd_effect(&eff).await.is_ok() {
            self.last_written_rgb = Some(rgb);
            self.last_write_ts = now_s;
            Some(rgb)
        } else {
            None
        }
    }

    pub fn shutdown_clean(&mut self) {
        self.active_dirty = false;
        let _ = fs::remove_file(&self.journal_path);
    }
}
