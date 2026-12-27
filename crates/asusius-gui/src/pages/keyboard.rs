// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Keyboard Lighting control page: Backlight brightness, Hardware Aura across all 12 modes
//! with TUF 2-colour Breathe software-gradient bridge, and all 10 Software Effects with 41
//! typed parameter rows, live preview, notification flash, and daemon service controls.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::f64::consts::{PI, TAU};
use std::rc::Rc;
use std::time::Instant;

use asusius_core::config::{config_path, AppConfig, ConfigPatch, KbdIdleConfig};
use asusius_core::models::{
    aura_mode_name, AuraMoodSpec, KbdEffect, KbdPowerZoneState, KbdRgbState, Profile, AURA_MOODS,
};
use asusius_sys::sampler::TelemetrySnapshot;
use asusius_sys::services::ServiceAction;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use serde_json::{json, Map, Value};

use crate::pages::{
    a11y_name, action_button, confirm_dialog, esc, info_row, pill_label, prefs_scroll_page,
    rgb_from_rgba, rgba_from_rgb, set_pill_tone, PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{
    format_hex_rgb, hardware_two_colour, kbd_controls, parse_hex_color_rgb, speed_index, FrameGate,
    BREATHE_PERIODS, BRIGHTNESS_NAMES, DEFAULT_COLOUR2, GRADIENT_DIP, PALETTES, SOFTWARE_EFFECTS,
};
use crate::widgets::{palette_buttons, ColorSwatch, EffectSwatch, KeyboardPreview};

const HW_NOTE: &str = "Runs on the keyboard itself, no CPU cost.";
const SPEEDS: [(&str, u32); 3] = [("Slow", 0), ("Medium", 1), ("Fast", 2)];
const DIRECTIONS: [(&str, u32); 4] = [("Right", 0), ("Left", 1), ("Up", 2), ("Down", 3)];
const RAW_SPEEDS: [u32; 3] = [0xE1, 0xEB, 0xF5];

#[derive(Clone, Copy)]
enum ParamKind {
    Colour(&'static str),
    Bool(bool),
    Choice(&'static [&'static str], &'static str),
    Int(i32, i32, i32, i32),
    Float(f64, f64, f64, f64),
}

#[derive(Clone, Copy)]
struct ParamSpec {
    key: &'static str,
    label: &'static str,
    kind: ParamKind,
}

const TEMP_SOURCES: &[&str] = &["cpu", "gpu", "max"];
const AUDIO_BANDS: &[&str] = &["bass", "mid", "treble", "full"];
const SPECTRUM_STYLES: &[&str] = &["bands", "meter"];

fn effect_params_spec(id: &str) -> &'static [ParamSpec] {
    match id {
        "temperature" => &[
            ParamSpec {
                key: "source",
                label: "Sensor",
                kind: ParamKind::Choice(TEMP_SOURCES, "max"),
            },
            ParamSpec {
                key: "low",
                label: "Cool at (°C)",
                kind: ParamKind::Int(45, 20, 90, 1),
            },
            ParamSpec {
                key: "high",
                label: "Hot at (°C)",
                kind: ParamKind::Int(90, 40, 110, 1),
            },
            ParamSpec {
                key: "cool",
                label: "Cool colour",
                kind: ParamKind::Colour("#2f6fdf"),
            },
            ParamSpec {
                key: "warm",
                label: "Warm colour",
                kind: ParamKind::Colour("#d2b88e"),
            },
            ParamSpec {
                key: "hot",
                label: "Hot colour",
                kind: ParamKind::Colour("#e0182d"),
            },
        ],
        "audio" => &[
            ParamSpec {
                key: "band",
                label: "Follow",
                kind: ParamKind::Choice(AUDIO_BANDS, "bass"),
            },
            ParamSpec {
                key: "base",
                label: "Resting colour",
                kind: ParamKind::Colour("#1a0a10"),
            },
            ParamSpec {
                key: "peak",
                label: "Beat colour",
                kind: ParamKind::Colour("#9e2a47"),
            },
            ParamSpec {
                key: "gain",
                label: "Sensitivity",
                kind: ParamKind::Float(1.2, 0.2, 4.0, 0.1),
            },
        ],
        "ambient" => &[ParamSpec {
            key: "boost",
            label: "Saturation",
            kind: ParamKind::Float(1.3, 1.0, 2.5, 0.1),
        }],
        "profile" => &[
            ParamSpec {
                key: "quiet",
                label: "Quiet",
                kind: ParamKind::Colour("#2f6fdf"),
            },
            ParamSpec {
                key: "balanced",
                label: "Balanced",
                kind: ParamKind::Colour("#d2b88e"),
            },
            ParamSpec {
                key: "performance",
                label: "Performance",
                kind: ParamKind::Colour("#9e2a47"),
            },
        ],
        "accent" => &[
            ParamSpec {
                key: "colour",
                label: "Colour",
                kind: ParamKind::Colour("#9e2a47"),
            },
            ParamSpec {
                key: "breathe",
                label: "Breathe",
                kind: ParamKind::Bool(false),
            },
            ParamSpec {
                key: "period",
                label: "Breath length (s)",
                kind: ParamKind::Float(4.0, 1.0, 20.0, 0.5),
            },
            ParamSpec {
                key: "follow_theme",
                label: "Follow Bordeaux theme",
                kind: ParamKind::Bool(false),
            },
        ],
        "spectrum" => &[
            ParamSpec {
                key: "style",
                label: "Style",
                kind: ParamKind::Choice(SPECTRUM_STYLES, "bands"),
            },
            ParamSpec {
                key: "bass",
                label: "Bass colour",
                kind: ParamKind::Colour("#e0182d"),
            },
            ParamSpec {
                key: "mid",
                label: "Mid colour",
                kind: ParamKind::Colour("#d2b88e"),
            },
            ParamSpec {
                key: "treble",
                label: "Treble colour",
                kind: ParamKind::Colour("#2f6fdf"),
            },
            ParamSpec {
                key: "gain",
                label: "Sensitivity",
                kind: ParamKind::Float(1.2, 0.2, 4.0, 0.1),
            },
            ParamSpec {
                key: "floor",
                label: "Resting level",
                kind: ParamKind::Float(0.08, 0.0, 0.6, 0.02),
            },
        ],
        "gradient" => &[
            ParamSpec {
                key: "colour1",
                label: "Colour 1",
                kind: ParamKind::Colour("#9e2a47"),
            },
            ParamSpec {
                key: "colour2",
                label: "Colour 2",
                kind: ParamKind::Colour("#d2b88e"),
            },
            ParamSpec {
                key: "period",
                label: "Cycle length (s)",
                kind: ParamKind::Float(4.0, 1.5, 30.0, 0.5),
            },
            ParamSpec {
                key: "dip",
                label: "Dim between colours",
                kind: ParamKind::Float(0.3, 0.0, 1.0, 0.05),
            },
        ],
        "rainbow" => &[
            ParamSpec {
                key: "period",
                label: "Cycle length (s)",
                kind: ParamKind::Float(20.0, 4.0, 300.0, 1.0),
            },
            ParamSpec {
                key: "saturation",
                label: "Saturation",
                kind: ParamKind::Float(1.0, 0.2, 1.0, 0.05),
            },
        ],
        "cpu" => &[
            ParamSpec {
                key: "low",
                label: "Idle below (%)",
                kind: ParamKind::Int(5, 0, 90, 1),
            },
            ParamSpec {
                key: "high",
                label: "Busy at (%)",
                kind: ParamKind::Int(85, 10, 100, 1),
            },
            ParamSpec {
                key: "idle",
                label: "Idle colour",
                kind: ParamKind::Colour("#2f6fdf"),
            },
            ParamSpec {
                key: "busy",
                label: "Busy colour",
                kind: ParamKind::Colour("#d2b88e"),
            },
            ParamSpec {
                key: "max",
                label: "Flat-out colour",
                kind: ParamKind::Colour("#e0182d"),
            },
        ],
        "night" => &[
            ParamSpec {
                key: "day",
                label: "Day colour",
                kind: ParamKind::Colour("#9e2a47"),
            },
            ParamSpec {
                key: "night",
                label: "Night colour",
                kind: ParamKind::Colour("#ff8a3d"),
            },
            ParamSpec {
                key: "start",
                label: "Evening starts (hour)",
                kind: ParamKind::Int(21, 0, 23, 1),
            },
            ParamSpec {
                key: "end",
                label: "Morning (hour)",
                kind: ParamKind::Int(7, 0, 23, 1),
            },
            ParamSpec {
                key: "fade",
                label: "Fade (min)",
                kind: ParamKind::Int(45, 0, 180, 5),
            },
            ParamSpec {
                key: "level",
                label: "Night brightness",
                kind: ParamKind::Float(0.35, 0.05, 1.0, 0.05),
            },
        ],
        _ => &[],
    }
}

fn effect_note(id: &str) -> Option<(&'static str, &'static str)> {
    match id {
        "audio" | "spectrum" => Some((
            "Audio source",
            "Reads the default output's monitor through parec or pw-record.",
        )),
        "ambient" => Some((
            "Needs permission",
            "GNOME asks once through the screen-sharing portal, then shows its sharing indicator in the top bar while this runs.",
        )),
        "gradient" => Some((
            "Note",
            "Runs in software for two-colour breathe on single-zone keyboards (TUF); uses direct kbd_rgb_mode via asusius-helper or optional asusd.",
        )),
        _ => None,
    }
}

fn default_param_value(p: &ParamSpec) -> Value {
    match p.kind {
        ParamKind::Colour(hex) => Value::String(hex.to_string()),
        ParamKind::Bool(b) => Value::Bool(b),
        ParamKind::Choice(_, def) => Value::String(def.to_string()),
        ParamKind::Int(def, _, _, _) => Value::from(def),
        ParamKind::Float(def, _, _, _) => Value::from(def),
    }
}

fn default_params_map(id: &str) -> Map<String, Value> {
    let mut m = Map::new();
    for p in effect_params_spec(id) {
        m.insert(p.key.to_string(), default_param_value(p));
    }
    m
}

fn period_to_speed_idx(period: f64) -> usize {
    BREATHE_PERIODS
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            (*a - period)
                .abs()
                .partial_cmp(&(*b - period).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(i, _)| i)
        .unwrap_or(1)
}

#[derive(Clone)]
struct KbdFormState {
    saved: Option<KbdEffect>,
    current: KbdEffect,
    builtins: BTreeMap<u32, KbdEffect>,
    drafts: BTreeMap<u32, KbdEffect>,
    modes: Vec<u32>,
    device_type: Option<u32>,
    blend: bool,
    saved_blend: bool,
    raw_speed: bool,
}

impl Default for KbdFormState {
    fn default() -> Self {
        Self {
            saved: None,
            current: KbdEffect::default(),
            builtins: BTreeMap::new(),
            drafts: BTreeMap::new(),
            modes: vec![0, 1, 2, 10],
            device_type: None,
            blend: false,
            saved_blend: false,
            raw_speed: false,
        }
    }
}

impl KbdFormState {
    fn load(&mut self, info: Option<&KbdRgbState>, cfg: &AppConfig) {
        let Some(st) = info else {
            return;
        };
        let mut saved = st.mode_data.clone();
        self.device_type = Some(st.device_type);
        self.builtins = st.builtins.clone();
        self.builtins.insert(saved.mode, saved.clone());
        let mut modes: Vec<u32> = st
            .supported_modes
            .iter()
            .copied()
            .filter(|m| aura_mode_name(*m).is_some())
            .collect();
        if modes.is_empty() {
            modes.push(saved.mode);
        }
        self.modes = modes;
        self.blend = false;

        if cfg.effects.active.as_deref() == Some("gradient")
            && self.modes.contains(&1)
            && !hardware_two_colour(self.device_type)
        {
            let base = self.builtins.get(&1).cloned().unwrap_or(KbdEffect {
                mode: 1,
                ..KbdEffect::default()
            });
            let g_obj = cfg
                .effects
                .params
                .get("gradient")
                .and_then(|v| v.as_object());
            let c1 = g_obj
                .and_then(|m| m.get("colour1"))
                .and_then(|v| v.as_str())
                .and_then(parse_hex_color_rgb)
                .unwrap_or([158, 42, 71]);
            let c2 = g_obj
                .and_then(|m| m.get("colour2"))
                .and_then(|v| v.as_str())
                .and_then(parse_hex_color_rgb)
                .unwrap_or(DEFAULT_COLOUR2);
            let period = g_obj
                .and_then(|m| m.get("period"))
                .and_then(|v| v.as_f64())
                .unwrap_or(4.0);
            let si = period_to_speed_idx(period);
            let spd = if base.speed > 2 {
                RAW_SPEEDS[si]
            } else {
                si as u32
            };
            saved = KbdEffect {
                mode: 1,
                zone: base.zone,
                colour1: c1,
                colour2: c2,
                speed: spd,
                direction: base.direction,
            };
            self.builtins.insert(1, saved.clone());
            self.blend = true;
        }
        self.saved_blend = self.blend;
        self.saved = Some(saved.clone());
        self.current = saved.clone();
        self.drafts.clear();
        self.raw_speed = saved.speed > 2;
    }

    fn fill_colour2(&self, mut eff: KbdEffect) -> KbdEffect {
        if matches!(eff.mode, 1 | 4) && eff.colour2 == [0, 0, 0] {
            eff.colour2 = if eff.colour1 != DEFAULT_COLOUR2 {
                DEFAULT_COLOUR2
            } else {
                [242, 232, 218]
            };
        }
        eff
    }

    fn select_mode(&mut self, mode: u32) {
        if mode == self.current.mode {
            return;
        }
        self.drafts.insert(self.current.mode, self.current.clone());
        let next = self
            .drafts
            .get(&mode)
            .cloned()
            .or_else(|| self.builtins.get(&mode).cloned())
            .unwrap_or(KbdEffect {
                mode,
                zone: self.current.zone,
                colour1: self.current.colour1,
                colour2: self.current.colour2,
                speed: self.current.speed,
                direction: self.current.direction,
            });
        let same_as_saved = self.saved.as_ref().is_some_and(|s| s.mode == mode);
        self.current = if same_as_saved {
            next
        } else {
            self.fill_colour2(next)
        };
    }

    fn dirty(&self) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|s| *s != self.current || self.blend != self.saved_blend)
    }

    fn encode_speed(&self, idx: usize) -> u32 {
        let cl = idx.min(2);
        if self.raw_speed {
            RAW_SPEEDS[cl]
        } else {
            cl as u32
        }
    }
}

fn eval_software_rgb(
    effect_id: &str,
    vals: &Map<String, Value>,
    tele: Option<&TelemetrySnapshot>,
    profile: Option<Profile>,
    t_s: f64,
) -> [u8; 3] {
    let col = |key: &str, fb: [u8; 3]| -> [u8; 3] {
        vals.get(key)
            .and_then(|v| v.as_str())
            .and_then(parse_hex_color_rgb)
            .unwrap_or(fb)
    };
    let num = |key: &str, fb: f64| -> f64 {
        vals.get(key)
            .and_then(|v| v.as_f64())
            .filter(|x| x.is_finite())
            .unwrap_or(fb)
    };
    let flag =
        |key: &str, fb: bool| -> bool { vals.get(key).and_then(|v| v.as_bool()).unwrap_or(fb) };
    let txt = |key: &str, fb: &str| -> String {
        vals.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or(fb)
            .to_string()
    };

    let blend = |a: [u8; 3], b: [u8; 3], k: f64| -> [u8; 3] {
        let f = k.clamp(0.0, 1.0);
        [
            (f64::from(a[0]) + (f64::from(b[0]) - f64::from(a[0])) * f).round() as u8,
            (f64::from(a[1]) + (f64::from(b[1]) - f64::from(a[1])) * f).round() as u8,
            (f64::from(a[2]) + (f64::from(b[2]) - f64::from(a[2])) * f).round() as u8,
        ]
    };
    let scale = |c: [u8; 3], f: f64| -> [u8; 3] {
        let k = f.clamp(0.0, 1.0);
        [
            (f64::from(c[0]) * k).round() as u8,
            (f64::from(c[1]) * k).round() as u8,
            (f64::from(c[2]) * k).round() as u8,
        ]
    };
    let grad3 = |a: [u8; 3], b: [u8; 3], c: [u8; 3], t: f64| -> [u8; 3] {
        let u = t.clamp(0.0, 1.0) * 2.0;
        if u <= 1.0 {
            blend(a, b, u)
        } else {
            blend(b, c, u - 1.0)
        }
    };

    match effect_id {
        "profile" => match profile.unwrap_or(Profile::Balanced) {
            Profile::Quiet => col("quiet", [47, 111, 223]),
            Profile::Balanced => col("balanced", DEFAULT_COLOUR2),
            Profile::Performance => col("performance", [158, 42, 71]),
        },
        "accent" => {
            let base = col("colour", [158, 42, 71]);
            if flag("breathe", false) {
                let period = num("period", 4.0).clamp(1.0, 20.0);
                let k = 0.5 - 0.5 * ((t_s / period).rem_euclid(1.0) * TAU).cos();
                scale(base, 0.12 + 0.88 * k)
            } else {
                base
            }
        }
        "gradient" => {
            let c1 = col("colour1", [158, 42, 71]);
            let c2 = col("colour2", DEFAULT_COLOUR2);
            let period = num("period", 4.0).clamp(1.5, 30.0);
            let dip = num("dip", 0.3).clamp(0.0, 1.0);
            let k = 0.5 - 0.5 * ((t_s / period).rem_euclid(1.0) * TAU).cos();
            scale(blend(c1, c2, k), 1.0 - dip * (PI * k).sin())
        }
        "rainbow" => {
            let period = num("period", 20.0).clamp(4.0, 300.0);
            let sat = num("saturation", 1.0).clamp(0.2, 1.0);
            let h = (t_s / period).rem_euclid(1.0) * 6.0;
            let i = h.floor() as i32;
            let f = h - f64::from(i);
            let p = 1.0 - sat;
            let q = 1.0 - sat * f;
            let t = 1.0 - sat * (1.0 - f);
            let (r, g, b) = match i.rem_euclid(6) {
                0 => (1.0, t, p),
                1 => (q, 1.0, p),
                2 => (p, 1.0, t),
                3 => (p, q, 1.0),
                4 => (t, p, 1.0),
                _ => (1.0, p, q),
            };
            [
                (r * 255.0).round() as u8,
                (g * 255.0).round() as u8,
                (b * 255.0).round() as u8,
            ]
        }
        "temperature" => {
            let lo = num("low", 45.0);
            let hi = num("high", 90.0).max(lo + 1.0);
            let cool = col("cool", [47, 111, 223]);
            let warm = col("warm", DEFAULT_COLOUR2);
            let hot = col("hot", [224, 24, 45]);
            let reading = tele.and_then(|s| match txt("source", "max").as_str() {
                "cpu" => s.cpu.temp_c.or(s.fans.cpu_temp_c),
                "gpu" => s.dgpu.temp_c.or(s.fans.dgpu_temp_c).or(s.cpu.temp_c),
                _ => {
                    let c = s.cpu.temp_c.or(s.fans.cpu_temp_c);
                    let g = s.dgpu.temp_c.or(s.fans.dgpu_temp_c);
                    c.zip(g).map(|(a, b)| a.max(b)).or(c).or(g)
                }
            });
            match reading {
                Some(t) => grad3(cool, warm, hot, (t - lo) / (hi - lo)),
                None => warm,
            }
        }
        "cpu" => {
            let lo = num("low", 5.0);
            let hi = num("high", 85.0).max(lo + 1.0);
            let idle = col("idle", [47, 111, 223]);
            let busy = col("busy", DEFAULT_COLOUR2);
            let max_c = col("max", [224, 24, 45]);
            match tele.map(|s| s.cpu.total_pct) {
                Some(pct) => grad3(idle, busy, max_c, (pct - lo) / (hi - lo)),
                None => idle,
            }
        }
        "night" => {
            let day = col("day", [158, 42, 71]);
            let night_c = col("night", [255, 138, 61]);
            let start_m = num("start", 21.0) * 60.0;
            let end_m = num("end", 7.0) * 60.0;
            let fade_m = num("fade", 45.0).max(0.0);
            let level = num("level", 0.35).clamp(0.05, 1.0);
            let cur_m = glib::DateTime::now_local()
                .ok()
                .map(|dt| f64::from(dt.hour() * 60 + dt.minute()) + dt.seconds() / 60.0)
                .unwrap_or(720.0);
            let span = (end_m - start_m).rem_euclid(1440.0);
            let pos = (cur_m - start_m).rem_euclid(1440.0);
            let k = if span <= 0.0 || pos > span {
                0.0
            } else if fade_m <= 0.0 {
                1.0
            } else {
                (pos / fade_m).min((span - pos) / fade_m).min(1.0)
            };
            scale(blend(day, night_c, k), 1.0 - (1.0 - level) * k)
        }
        "audio" => {
            let base = col("base", [26, 10, 16]);
            let peak = col("peak", [158, 42, 71]);
            let gain = num("gain", 1.2).clamp(0.2, 4.0);
            let pulse = (0.5 - 0.5 * (t_s * 3.0).cos()) * 0.55;
            blend(base, peak, (pulse * gain).clamp(0.0, 1.0).powf(1.5))
        }
        "spectrum" => {
            let bass = col("bass", [224, 24, 45]);
            let mid = col("mid", DEFAULT_COLOUR2);
            let treble = col("treble", [47, 111, 223]);
            let floor = num("floor", 0.08).clamp(0.0, 0.6);
            let k = 0.5 - 0.5 * (t_s * 2.2).cos();
            scale(
                grad3(bass, mid, treble, k),
                floor + (1.0 - floor) * (0.4 + 0.6 * k),
            )
        }
        "ambient" => [158, 42, 71],
        _ => [158, 42, 71],
    }
}

struct SoftState {
    config: AppConfig,
    values: BTreeMap<String, Map<String, Value>>,
    selected: Option<String>,
    notif_enabled: bool,
    notif_colour: [u8; 3],
    notif_duration_ms: u32,
    smoothing_s: f64,
    fps: u32,
    daemon_running: bool,
    daemon_status: DaemonStatus,
    last_tele: Option<TelemetrySnapshot>,
    active_profile: Option<Profile>,
    last_error: Option<String>,
    pending_hw_after_release: Option<KbdEffect>,
    flash_until: f64,
    gate: FrameGate,
    t0: Instant,
}

struct UiRefs {
    ctx: PageContext,
    color_dialog: gtk4::ColorDialog,
    preview: KeyboardPreview,
    hud_pill: gtk4::Label,
    swatch: EffectSwatch,
    mood_flow_btns: Vec<gtk4::Button>,
    mood_more_btn: gtk4::MenuButton,
    bri_row: adw::ActionRow,
    bri_btns: Vec<gtk4::ToggleButton>,
    brightness: Cell<u32>,
    quiet_hw: Cell<bool>,

    // Unified effect editor
    effect_grp: adw::PreferencesGroup,
    apply_effect_btn: gtk4::Button,
    source_hw_btn: gtk4::ToggleButton,
    source_soft_btn: gtk4::ToggleButton,
    hw_online: Cell<bool>,
    pending_hw_write: Cell<bool>,
    pending_soft_write: Cell<bool>,
    hw_err_active: Cell<bool>,
    mode_dd: adw::ComboRow,
    blend_row: adw::SwitchRow,
    palette_row: adw::ActionRow,
    c1_row: adw::ActionRow,
    c1_btn: gtk4::ColorDialogButton,
    c2_row: adw::ActionRow,
    c2_btn: gtk4::ColorDialogButton,
    speed_row: adw::ComboRow,
    dir_row: adw::ComboRow,
    fx_err: adw::ActionRow,
    form: RefCell<KbdFormState>,

    // Software section inside unified editor
    soft_desc_row: adw::ActionRow,
    soft_pick: adw::ComboRow,
    soft_param_rows: RefCell<Vec<gtk4::Widget>>,
    soft_note: adw::ActionRow,
    soft_adv_exp: adw::ExpanderRow,
    soft_smooth_row: adw::SpinRow,
    soft_fps_row: adw::SpinRow,
    soft_flash_sw: adw::SwitchRow,
    soft_flash_col_row: adw::ActionRow,
    soft_flash_col_btn: gtk4::ColorDialogButton,
    soft_flash_dur_row: adw::SpinRow,
    soft_prev_row: adw::ActionRow,
    soft_test_flash: gtk4::Button,
    soft_hex: gtk4::Label,
    soft_swatch: ColorSwatch,
    soft_dirty: Cell<bool>,
    svc_row: adw::ActionRow,
    svc_pill: gtk4::Label,
    svc_btn: gtk4::Button,
    quiet_power: Cell<bool>,
    idle_cfg: RefCell<KbdIdleConfig>,
    idle_sw: adw::SwitchRow,
    idle_ac_spin: adw::SpinRow,
    idle_bat_spin: adw::SpinRow,
    idle_ac_bri_row: adw::ComboRow,
    idle_bat_bri_row: adw::ComboRow,
    power_states: RefCell<Vec<KbdPowerZoneState>>,
    ps_boot_sw: adw::SwitchRow,
    ps_awake_sw: adw::SwitchRow,
    ps_sleep_sw: adw::SwitchRow,
    ps_shutdown_sw: adw::SwitchRow,
    quiet_soft: Cell<bool>,
    soft: RefCell<SoftState>,
    timer: RefCell<Option<glib::SourceId>>,
    visible: Cell<bool>,
    hw_note: RefCell<String>,
}

pub struct KeyboardPage {
    root: adw::PreferencesPage,
    ui: Rc<UiRefs>,
}

impl KeyboardPage {
    pub fn new(ctx: PageContext) -> Self {
        let initial_cfg = AppConfig::load(Some(&config_path())).unwrap_or_default();
        let mut init_values = BTreeMap::new();
        for fx in SOFTWARE_EFFECTS {
            let mut m = default_params_map(fx.id);
            if let Some(obj) = initial_cfg
                .effects
                .params
                .get(fx.id)
                .and_then(|v| v.as_object())
            {
                for (k, v) in obj {
                    m.insert(k.clone(), v.clone());
                }
            }
            init_values.insert(fx.id.to_string(), m);
        }
        let init_notif_col = parse_hex_color_rgb(&initial_cfg.effects.notifications.colour)
            .unwrap_or([255, 255, 255]);

        // 1. Live Deck Preview (proportional physical geometry)
        let g_prev = adw::PreferencesGroup::new();
        g_prev.set_title("Keyboard lighting");
        let prev_badges = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        prev_badges.set_valign(gtk4::Align::Center);
        let zone_pill = pill_label("Single zone", "dim");
        let hud_pill = pill_label("High · #9E2A47", "accent");
        prev_badges.append(&zone_pill);
        prev_badges.append(&hud_pill);
        g_prev.set_header_suffix(Some(&prev_badges));
        let preview = KeyboardPreview::new(480, 184);
        preview.set_rgb([158, 42, 71], 3);
        g_prev.add(preview.widget());

        // 2. Backlight Brightness directly below preview
        let g_bri = adw::PreferencesGroup::new();
        g_bri.set_title("Backlight");
        let bri_row = adw::ActionRow::new();
        bri_row.set_title("Brightness");
        let bri_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        bri_box.set_valign(gtk4::Align::Center);
        bri_box.add_css_class("linked");
        bri_box.add_css_class("bri-toggle");
        let mut bri_btns = Vec::new();
        let mut first_b: Option<gtk4::ToggleButton> = None;
        for (idx, name) in BRIGHTNESS_NAMES.iter().enumerate() {
            let b = gtk4::ToggleButton::with_label(name);
            if idx == 3 {
                b.set_active(true);
            }
            if let Some(ref g) = first_b {
                b.set_group(Some(g));
            } else {
                first_b = Some(b.clone());
            }
            bri_box.append(&b);
            bri_btns.push(b);
        }
        bri_row.add_suffix(&bri_box);
        g_bri.add(&bri_row);

        // 3. Lighting presets (compact chips + overflow More menu on narrow widths)
        let g_moods = adw::PreferencesGroup::new();
        g_moods.set_title("Lighting presets");
        let moods_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let moods_flow = gtk4::FlowBox::new();
        moods_flow.set_selection_mode(gtk4::SelectionMode::None);
        moods_flow.set_homogeneous(false);
        moods_flow.set_min_children_per_line(1);
        moods_flow.set_max_children_per_line(5);
        moods_flow.set_column_spacing(8);
        moods_flow.set_row_spacing(6);
        moods_flow.set_hexpand(true);
        let mut mood_btns: Vec<(AuraMoodSpec, gtk4::Button)> = Vec::with_capacity(AURA_MOODS.len());
        let mut mood_flow_btns: Vec<gtk4::Button> = Vec::with_capacity(AURA_MOODS.len());
        for &m in AURA_MOODS {
            let btn = gtk4::Button::new();
            btn.add_css_class("preset-chip");
            let inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            match m.id {
                "profile-linked" => {
                    inner.append(&gtk4::Image::from_icon_name(
                        "power-profile-balanced-symbolic",
                    ));
                }
                "stealth-off" => {
                    inner.append(&gtk4::Image::from_icon_name(
                        "display-brightness-off-symbolic",
                    ));
                }
                _ => {
                    let rgb = parse_hex_color_rgb(m.colour).unwrap_or([158, 42, 71]);
                    let dot = ColorSwatch::new(rgb, 12);
                    inner.append(dot.widget());
                }
            }
            inner.append(&gtk4::Label::new(Some(m.title)));
            btn.set_child(Some(&inner));
            btn.set_tooltip_text(Some(m.subtitle));
            moods_flow.insert(&btn, -1);
            if let Some(ch) = btn.parent() {
                ch.set_focusable(false);
            }
            mood_flow_btns.push(btn.clone());
            mood_btns.push((m, btn));
        }

        let mood_pop = gtk4::Popover::new();
        let mood_pop_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        mood_pop_box.set_margin_top(6);
        mood_pop_box.set_margin_bottom(6);
        mood_pop_box.set_margin_start(6);
        mood_pop_box.set_margin_end(6);
        let mut mood_pop_btns: Vec<(AuraMoodSpec, gtk4::Button)> = Vec::new();
        for &m in AURA_MOODS.iter().skip(2) {
            let b = gtk4::Button::with_label(m.title);
            b.add_css_class("flat");
            if let Some(lbl) = b.child().and_then(|c| c.downcast::<gtk4::Label>().ok()) {
                lbl.set_xalign(0.0);
            }
            mood_pop_box.append(&b);
            mood_pop_btns.push((m, b));
        }
        mood_pop.set_child(Some(&mood_pop_box));
        let mood_more_btn = gtk4::MenuButton::new();
        mood_more_btn.set_popover(Some(&mood_pop));
        mood_more_btn.set_valign(gtk4::Align::Start);
        mood_more_btn.set_visible(false);
        if let Some(tb) = mood_more_btn.first_child() {
            tb.add_css_class("preset-chip");
        }
        let more_inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        more_inner.append(&gtk4::Label::new(Some("More")));
        more_inner.append(&gtk4::Image::from_icon_name("pan-down-symbolic"));
        mood_more_btn.set_child(Some(&more_inner));

        moods_bar.append(&moods_flow);
        moods_bar.append(&mood_more_btn);
        g_moods.add(&moods_bar);

        // 4. Unified Lighting effect editor ([Built-in | Software] + single Apply effect)
        let effect_grp = adw::PreferencesGroup::new();
        effect_grp.set_title("Lighting effect");
        effect_grp.set_description(Some(HW_NOTE));
        let apply_effect_btn = action_button("Apply effect", "suggested-action", None);
        apply_effect_btn.set_sensitive(false);
        effect_grp.set_header_suffix(Some(&apply_effect_btn));

        let init_is_soft = initial_cfg.effects.active.is_some();
        let source_row = adw::ActionRow::new();
        source_row.set_title("Effect source");
        let source_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        source_box.set_valign(gtk4::Align::Center);
        source_box.add_css_class("linked");
        let source_hw_btn = gtk4::ToggleButton::with_label("Built-in");
        let source_soft_btn = gtk4::ToggleButton::with_label("Software");
        source_soft_btn.set_group(Some(&source_hw_btn));
        source_hw_btn.set_active(!init_is_soft);
        source_soft_btn.set_active(init_is_soft);
        source_box.append(&source_hw_btn);
        source_box.append(&source_soft_btn);
        source_row.add_suffix(&source_box);
        effect_grp.add(&source_row);

        let mode_dd = adw::ComboRow::new();
        mode_dd.set_title("Effect");
        mode_dd.set_subtitle_lines(0);
        let init_mode_names: Vec<&str> = [0u32, 1, 2, 10]
            .into_iter()
            .filter_map(aura_mode_name)
            .collect();
        mode_dd.set_model(Some(&gtk4::StringList::new(&init_mode_names)));
        let swatch = EffectSwatch::new();
        swatch
            .widget()
            .set_tooltip_text(Some("How the effect's colour moves"));
        mode_dd.add_suffix(swatch.widget());

        let blend_row = adw::SwitchRow::new();
        blend_row.set_title("Two colours");
        blend_row.set_subtitle("Fade Colour 1 – Colour 2 using the background service.");
        blend_row.set_subtitle_lines(0);

        let palette_row = adw::ActionRow::new();
        palette_row.set_title("Palette");
        palette_row.set_subtitle("Sets Colour 1 and Colour 2");

        let shared_color_dialog = gtk4::ColorDialog::new();
        shared_color_dialog.set_with_alpha(false);
        shared_color_dialog.set_title("Choose colour");

        let c1_btn = gtk4::ColorDialogButton::new(Some(shared_color_dialog.clone()));
        c1_btn.set_rgba(&rgba_from_rgb([158, 42, 71]));
        c1_btn.set_valign(gtk4::Align::Center);
        c1_btn.set_tooltip_text(Some("Choose Colour 1"));
        a11y_name(&c1_btn, "Choose Colour 1");
        let c1_row = adw::ActionRow::new();
        c1_row.set_title("Colour 1");
        c1_row.add_suffix(&c1_btn);

        let c2_btn = gtk4::ColorDialogButton::new(Some(shared_color_dialog.clone()));
        c2_btn.set_rgba(&rgba_from_rgb(DEFAULT_COLOUR2));
        c2_btn.set_valign(gtk4::Align::Center);
        c2_btn.set_tooltip_text(Some("Choose Colour 2"));
        a11y_name(&c2_btn, "Choose Colour 2");
        let c2_row = adw::ActionRow::new();
        c2_row.set_title("Colour 2");
        c2_row.add_suffix(&c2_btn);

        let speed_labels: Vec<&str> = SPEEDS.iter().map(|(l, _)| *l).collect();
        let speed_row = adw::ComboRow::new();
        speed_row.set_title("Speed");
        speed_row.set_model(Some(&gtk4::StringList::new(&speed_labels)));
        speed_row.set_selected(1);

        let dir_labels: Vec<&str> = DIRECTIONS.iter().map(|(l, _)| *l).collect();
        let dir_row = adw::ComboRow::new();
        dir_row.set_title("Direction");
        dir_row.set_model(Some(&gtk4::StringList::new(&dir_labels)));

        let fx_err = info_row("Effects unavailable", "", "dialog-warning-symbolic");
        fx_err.set_visible(false);

        effect_grp.add(&mode_dd);
        effect_grp.add(&blend_row);
        effect_grp.add(&palette_row);
        effect_grp.add(&c1_row);
        effect_grp.add(&c2_row);
        effect_grp.add(&speed_row);
        effect_grp.add(&dir_row);
        effect_grp.add(&fx_err);

        // Software section rows (toggled cleanly by Effect source)
        let soft_desc_row = info_row(
            "Software lighting",
            "Software effects use the background service. Turn them off to restore built-in lighting.",
            "dialog-information-symbolic",
        );
        effect_grp.add(&soft_desc_row);

        let mut soft_titles = vec!["Off"];
        for fx in SOFTWARE_EFFECTS {
            soft_titles.push(fx.title);
        }
        let soft_pick = adw::ComboRow::new();
        soft_pick.set_title("Effect");
        soft_pick.set_subtitle_lines(0);
        soft_pick.set_model(Some(&gtk4::StringList::new(&soft_titles)));
        let init_soft_idx = initial_cfg
            .effects
            .active
            .as_deref()
            .and_then(|id| SOFTWARE_EFFECTS.iter().position(|fx| fx.id == id))
            .map(|i| i + 1)
            .unwrap_or(0);
        soft_pick.set_selected(init_soft_idx as u32);
        effect_grp.add(&soft_pick);

        let soft_note = info_row("", "", "dialog-information-symbolic");
        soft_note.set_visible(false);
        effect_grp.add(&soft_note);

        let soft_smooth_row = adw::SpinRow::with_range(0.0, 5.0, 0.05);
        soft_smooth_row.set_title("Transition smoothing (s)");
        soft_smooth_row.set_subtitle("Exponential colour damping across rapid changes");
        soft_smooth_row.set_digits(2);
        soft_smooth_row.set_value(initial_cfg.effects.smoothing_s);

        let soft_fps_row = adw::SpinRow::with_range(1.0, 60.0, 1.0);
        soft_fps_row.set_title("Target FPS");
        soft_fps_row.set_value(f64::from(initial_cfg.effects.fps));

        let soft_flash_sw = adw::SwitchRow::new();
        soft_flash_sw.set_title("Flash on notifications");
        soft_flash_sw.set_subtitle("Above any effect. Read-only session-bus monitor.");
        soft_flash_sw.add_prefix(&gtk4::Image::from_icon_name(
            "preferences-system-notifications-symbolic",
        ));
        soft_flash_sw.set_active(initial_cfg.effects.notifications.enabled);

        let soft_flash_col_btn = gtk4::ColorDialogButton::new(Some(shared_color_dialog.clone()));
        soft_flash_col_btn.set_rgba(&rgba_from_rgb(init_notif_col));
        soft_flash_col_btn.set_valign(gtk4::Align::Center);
        soft_flash_col_btn.set_tooltip_text(Some("Choose notification flash colour"));
        a11y_name(&soft_flash_col_btn, "Choose notification flash colour");
        let soft_flash_col_row = adw::ActionRow::new();
        soft_flash_col_row.set_title("Flash colour");
        soft_flash_col_row.add_suffix(&soft_flash_col_btn);

        let soft_flash_dur_row = adw::SpinRow::with_range(200.0, 5000.0, 50.0);
        soft_flash_dur_row.set_title("Flash duration (ms)");
        soft_flash_dur_row.set_value(f64::from(initial_cfg.effects.notifications.duration_ms));

        let soft_adv_exp = adw::ExpanderRow::new();
        soft_adv_exp.set_title("Advanced settings");
        soft_adv_exp.set_expanded(false);
        soft_adv_exp.add_row(&soft_smooth_row);
        soft_adv_exp.add_row(&soft_fps_row);
        soft_adv_exp.add_row(&soft_flash_sw);
        soft_adv_exp.add_row(&soft_flash_col_row);
        soft_adv_exp.add_row(&soft_flash_dur_row);

        let soft_prev_row = adw::ActionRow::new();
        soft_prev_row.set_title("Preview");
        soft_prev_row.set_subtitle("Simulated inputs");
        soft_prev_row.add_prefix(&gtk4::Image::from_icon_name("view-reveal-symbolic"));
        let soft_test_flash = action_button("Flash", "flat", None);
        soft_test_flash.set_tooltip_text(Some("Preview a notification flash"));
        let soft_hex = gtk4::Label::new(None);
        soft_hex.add_css_class("numeric");
        soft_hex.add_css_class("dim-label");
        soft_hex.set_valign(gtk4::Align::Center);
        let soft_swatch = ColorSwatch::new([158, 42, 71], 28);
        soft_prev_row.add_suffix(&soft_test_flash);
        soft_prev_row.add_suffix(&soft_hex);
        soft_prev_row.add_suffix(soft_swatch.widget());
        effect_grp.add(&soft_prev_row);
        effect_grp.add(&soft_adv_exp);

        let svc_row = adw::ActionRow::new();
        svc_row.set_title("Background service");
        svc_row.set_subtitle("Checking… Runs effects, automation rules and update checks.");
        svc_row.set_subtitle_lines(0);
        svc_row.add_prefix(&gtk4::Image::from_icon_name("system-run-symbolic"));
        let svc_pill = pill_label("Stopped", "dim");
        let svc_enable_btn = action_button("Auto-start", "flat", None);
        svc_enable_btn.set_tooltip_text(Some("Enable asusiusd user service at login"));
        let svc_btn = action_button("Start", "", None);
        svc_row.add_suffix(&svc_pill);
        svc_row.add_suffix(&svc_enable_btn);
        svc_row.add_suffix(&svc_btn);
        effect_grp.add(&svc_row);

        // Power & idle lighting group
        let g_power = adw::PreferencesGroup::new();
        g_power.set_title(&esc("Power & idle lighting"));
        g_power.set_description(Some(
            "Automatically dim the backlight when idle and control built-in lighting during boot or sleep.",
        ));

        let init_idle = initial_cfg.kbd_idle.clone();
        let idle_sw = adw::SwitchRow::new();
        idle_sw.set_title("Dim backlight when idle");
        idle_sw.set_subtitle("Requires the background service");
        idle_sw.set_active(init_idle.enabled);

        let idle_ac_spin = adw::SpinRow::with_range(0.0, 3600.0, 15.0);
        idle_ac_spin.set_title("On AC power (seconds)");
        idle_ac_spin.set_subtitle("0 keeps the backlight on");
        idle_ac_spin.set_value(f64::from(init_idle.ac_timeout_s));
        idle_ac_spin.set_sensitive(init_idle.enabled);

        let idle_bat_spin = adw::SpinRow::with_range(0.0, 3600.0, 15.0);
        idle_bat_spin.set_title("On battery (seconds)");
        idle_bat_spin.set_subtitle("0 keeps the backlight on");
        idle_bat_spin.set_value(f64::from(init_idle.battery_timeout_s));
        idle_bat_spin.set_sensitive(init_idle.enabled);

        let bri_choices = ["Unchanged", "Off", "Low", "Medium", "High"];
        let idle_ac_bri_row = adw::ComboRow::new();
        idle_ac_bri_row.set_title("On AC brightness");
        idle_ac_bri_row.set_subtitle("Applied when plugged in");
        idle_ac_bri_row.set_model(Some(&gtk4::StringList::new(&bri_choices)));
        idle_ac_bri_row.set_selected(init_idle.ac_brightness.map_or(0, |v| (v + 1).min(4)));

        let idle_bat_bri_row = adw::ComboRow::new();
        idle_bat_bri_row.set_title("On battery brightness");
        idle_bat_bri_row.set_subtitle("Applied when unplugged");
        idle_bat_bri_row.set_model(Some(&gtk4::StringList::new(&bri_choices)));
        idle_bat_bri_row.set_selected(init_idle.battery_brightness.map_or(0, |v| (v + 1).min(4)));

        let ps_boot_sw = adw::SwitchRow::new();
        ps_boot_sw.set_title("Light on boot");
        ps_boot_sw.set_visible(false);
        let ps_awake_sw = adw::SwitchRow::new();
        ps_awake_sw.set_title("Light while awake");
        ps_awake_sw.set_visible(false);
        let ps_sleep_sw = adw::SwitchRow::new();
        ps_sleep_sw.set_title("Light during sleep");
        ps_sleep_sw.set_visible(false);
        let ps_shutdown_sw = adw::SwitchRow::new();
        ps_shutdown_sw.set_title("Light on shutdown");
        ps_shutdown_sw.set_visible(false);

        g_power.add(&idle_sw);
        g_power.add(&idle_ac_spin);
        g_power.add(&idle_bat_spin);
        g_power.add(&idle_ac_bri_row);
        g_power.add(&idle_bat_bri_row);
        g_power.add(&ps_boot_sw);
        g_power.add(&ps_awake_sw);
        g_power.add(&ps_sleep_sw);
        g_power.add(&ps_shutdown_sw);

        let soft_state = SoftState {
            selected: initial_cfg.effects.active.clone(),
            notif_enabled: initial_cfg.effects.notifications.enabled,
            notif_colour: init_notif_col,
            notif_duration_ms: initial_cfg.effects.notifications.duration_ms,
            smoothing_s: initial_cfg.effects.smoothing_s,
            fps: initial_cfg.effects.fps,
            config: initial_cfg,
            values: init_values,
            daemon_running: false,
            daemon_status: DaemonStatus::default(),
            last_tele: ctx.hub.latest_telemetry(),
            active_profile: None,
            last_error: None,
            pending_hw_after_release: None,
            flash_until: 0.0,
            gate: FrameGate::default(),
            t0: Instant::now(),
        };

        let ui = Rc::new(UiRefs {
            ctx,
            color_dialog: shared_color_dialog,
            preview,
            hud_pill,
            swatch,
            mood_flow_btns,
            mood_more_btn,
            bri_row,
            bri_btns: bri_btns.clone(),
            brightness: Cell::new(3),
            quiet_hw: Cell::new(true),
            effect_grp,
            apply_effect_btn: apply_effect_btn.clone(),
            source_hw_btn: source_hw_btn.clone(),
            source_soft_btn: source_soft_btn.clone(),
            hw_online: Cell::new(true),
            pending_hw_write: Cell::new(false),
            pending_soft_write: Cell::new(false),
            hw_err_active: Cell::new(false),
            mode_dd: mode_dd.clone(),
            blend_row: blend_row.clone(),
            palette_row: palette_row.clone(),
            c1_row,
            c1_btn: c1_btn.clone(),
            c2_row,
            c2_btn: c2_btn.clone(),
            speed_row: speed_row.clone(),
            dir_row: dir_row.clone(),
            fx_err,
            form: RefCell::new(KbdFormState::default()),
            soft_desc_row,
            soft_pick: soft_pick.clone(),
            soft_param_rows: RefCell::new(Vec::new()),
            soft_note,
            soft_adv_exp,
            soft_smooth_row: soft_smooth_row.clone(),
            soft_fps_row: soft_fps_row.clone(),
            soft_flash_sw: soft_flash_sw.clone(),
            soft_flash_col_row,
            soft_flash_col_btn: soft_flash_col_btn.clone(),
            soft_flash_dur_row: soft_flash_dur_row.clone(),
            soft_prev_row,
            soft_test_flash: soft_test_flash.clone(),
            soft_hex,
            soft_swatch,
            soft_dirty: Cell::new(false),
            svc_row,
            svc_pill,
            svc_btn: svc_btn.clone(),
            quiet_power: Cell::new(true),
            idle_cfg: RefCell::new(init_idle),
            idle_sw: idle_sw.clone(),
            idle_ac_spin: idle_ac_spin.clone(),
            idle_bat_spin: idle_bat_spin.clone(),
            idle_ac_bri_row: idle_ac_bri_row.clone(),
            idle_bat_bri_row: idle_bat_bri_row.clone(),
            power_states: RefCell::new(Vec::new()),
            ps_boot_sw: ps_boot_sw.clone(),
            ps_awake_sw: ps_awake_sw.clone(),
            ps_sleep_sw: ps_sleep_sw.clone(),
            ps_shutdown_sw: ps_shutdown_sw.clone(),
            quiet_soft: Cell::new(true),
            soft: RefCell::new(soft_state),
            timer: RefCell::new(None),
            visible: Cell::new(false),
            hw_note: RefCell::new(HW_NOTE.to_string()),
        });

        // Add hardware palette buttons
        let ui_pal = Rc::downgrade(&ui);
        let pbox = palette_buttons(move |idx| {
            let Some(u) = ui_pal.upgrade() else { return };
            if let Some(&(_, a, b)) = PALETTES.get(idx) {
                {
                    let mut f = u.form.borrow_mut();
                    f.current.colour1 = a;
                    f.current.colour2 = b;
                }
                sync_hw_widgets(&u, true);
            }
        });
        ui.palette_row.add_suffix(&pbox);

        // Wire Curated Lighting presets (inline + overflow popover)
        for (mood, btn) in mood_btns {
            let ui_md = Rc::downgrade(&ui);
            btn.connect_clicked(move |_| {
                let Some(u) = ui_md.upgrade() else { return };
                apply_aura_mood(&u, mood);
            });
        }
        for (mood, btn) in mood_pop_btns {
            let ui_md = Rc::downgrade(&ui);
            let pop_w = mood_pop.downgrade();
            btn.connect_clicked(move |_| {
                if let Some(p) = pop_w.upgrade() {
                    p.popdown();
                }
                if let Some(u) = ui_md.upgrade() {
                    apply_aura_mood(&u, mood);
                }
            });
        }

        // Wire Effect source toggle ([Built-in | Software])
        {
            let ui_src = Rc::downgrade(&ui);
            source_hw_btn.connect_toggled(move |_| {
                if let Some(u) = ui_src.upgrade() {
                    sync_effect_source_visibility(&u);
                }
            });
        }
        {
            let ui_src = Rc::downgrade(&ui);
            source_soft_btn.connect_toggled(move |_| {
                if let Some(u) = ui_src.upgrade() {
                    sync_effect_source_visibility(&u);
                }
            });
        }

        // Wire brightness buttons
        for (lvl, btn) in bri_btns.into_iter().enumerate() {
            let ui_b = Rc::downgrade(&ui);
            btn.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                let Some(u) = ui_b.upgrade() else { return };
                u.brightness.set(lvl as u32);
                show_hw_preview(&u, false);
                if !u.quiet_hw.get() {
                    u.ctx.hub.send(GuiCommand::SetKbdBrightness(lvl as u32));
                }
            });
        }

        // Wire hardware controls
        let ui_mode = Rc::downgrade(&ui);
        mode_dd.connect_selected_notify(move |dd| {
            let Some(u) = ui_mode.upgrade() else { return };
            if u.quiet_hw.get() {
                return;
            }
            let sel = dd.selected() as usize;
            let mode_opt = u.form.borrow().modes.get(sel).copied();
            if let Some(m) = mode_opt {
                u.form.borrow_mut().select_mode(m);
                sync_hw_widgets(&u, true);
            }
        });

        let ui_blend = Rc::downgrade(&ui);
        blend_row.connect_active_notify(move |sw| {
            let Some(u) = ui_blend.upgrade() else { return };
            if u.quiet_hw.get() {
                return;
            }
            let on = sw.is_active();
            {
                let mut f = u.form.borrow_mut();
                f.blend = on;
                if on {
                    f.current = f.fill_colour2(f.current.clone());
                }
            }
            sync_hw_widgets(&u, true);
        });

        let ui_edit1 = Rc::downgrade(&ui);
        c1_btn.connect_rgba_notify(move |_| {
            if let Some(u) = ui_edit1.upgrade() {
                on_hw_edit(&u);
            }
        });
        let ui_edit2 = Rc::downgrade(&ui);
        c2_btn.connect_rgba_notify(move |_| {
            if let Some(u) = ui_edit2.upgrade() {
                on_hw_edit(&u);
            }
        });
        let ui_edit3 = Rc::downgrade(&ui);
        speed_row.connect_selected_notify(move |_| {
            if let Some(u) = ui_edit3.upgrade() {
                on_hw_edit(&u);
            }
        });
        let ui_edit4 = Rc::downgrade(&ui);
        dir_row.connect_selected_notify(move |_| {
            if let Some(u) = ui_edit4.upgrade() {
                on_hw_edit(&u);
            }
        });

        let ui_apply_eff = Rc::downgrade(&ui);
        apply_effect_btn.connect_clicked(move |_| {
            if let Some(u) = ui_apply_eff.upgrade() {
                if u.source_soft_btn.is_active() {
                    apply_software(&u);
                } else {
                    apply_hardware(&u);
                }
            }
        });

        // Wire software controls
        let ui_sp = Rc::downgrade(&ui);
        soft_pick.connect_selected_notify(move |dd| {
            let Some(u) = ui_sp.upgrade() else { return };
            if u.quiet_soft.get() {
                return;
            }
            let idx = dd.selected() as usize;
            let next_id = if idx == 0 {
                None
            } else {
                SOFTWARE_EFFECTS.get(idx - 1).map(|fx| fx.id.to_string())
            };
            u.soft.borrow_mut().selected = next_id;
            rebuild_soft_param_rows(&u);
            describe_hw(&u);
        });

        let ui_sm = Rc::downgrade(&ui);
        soft_smooth_row.connect_value_notify(move |sp| {
            let Some(u) = ui_sm.upgrade() else { return };
            if u.quiet_soft.get() {
                return;
            }
            u.soft.borrow_mut().smoothing_s = (sp.value() * 100.0).round() / 100.0;
            on_soft_edited(&u);
        });

        let ui_fps = Rc::downgrade(&ui);
        soft_fps_row.connect_value_notify(move |sp| {
            let Some(u) = ui_fps.upgrade() else { return };
            if u.quiet_soft.get() {
                return;
            }
            u.soft.borrow_mut().fps = sp.value().round().clamp(1.0, 60.0) as u32;
            on_soft_edited(&u);
        });

        let ui_nf = Rc::downgrade(&ui);
        soft_flash_sw.connect_active_notify(move |sw| {
            let Some(u) = ui_nf.upgrade() else { return };
            if u.quiet_soft.get() {
                return;
            }
            u.soft.borrow_mut().notif_enabled = sw.is_active();
            on_soft_edited(&u);
        });

        let ui_nfc = Rc::downgrade(&ui);
        soft_flash_col_btn.connect_rgba_notify(move |btn| {
            let Some(u) = ui_nfc.upgrade() else { return };
            if u.quiet_soft.get() {
                return;
            }
            u.soft.borrow_mut().notif_colour = rgb_from_rgba(&btn.rgba());
            on_soft_edited(&u);
        });

        let ui_nfd = Rc::downgrade(&ui);
        soft_flash_dur_row.connect_value_notify(move |sp| {
            let Some(u) = ui_nfd.upgrade() else { return };
            if u.quiet_soft.get() {
                return;
            }
            u.soft.borrow_mut().notif_duration_ms = sp.value().round().clamp(200.0, 5000.0) as u32;
            on_soft_edited(&u);
        });

        let ui_tf = Rc::downgrade(&ui);
        soft_test_flash.connect_clicked(move |_| {
            let Some(u) = ui_tf.upgrade() else { return };
            let mut s = u.soft.borrow_mut();
            let dur = f64::from(s.notif_duration_ms.clamp(200, 5000)) / 1000.0;
            s.flash_until = s.t0.elapsed().as_secs_f64() + dur;
            s.gate.wake();
            drop(s);
            render_soft_frame(&u);
            sync_soft_timer(&u);
        });

        let ui_svc = Rc::downgrade(&ui);
        svc_btn.connect_clicked(move |_| {
            let Some(u) = ui_svc.upgrade() else { return };
            let run = u.soft.borrow().daemon_running;
            let hub = Rc::clone(&u.ctx.hub);
            if run {
                confirm_dialog(
                    &u.ctx.window,
                    "Stop background service?",
                    "Stopping the service pauses keyboard effects, automation rules and background update checks. To stop only keyboard effects, choose Off and Apply.",
                    "Stop",
                    true,
                    move || {
                        hub.send(GuiCommand::ControlAsusiusd(ServiceAction::Stop));
                    },
                );
            } else {
                hub.send(GuiCommand::ControlAsusiusd(ServiceAction::Start));
            }
        });

        let ui_en = Rc::downgrade(&ui);
        svc_enable_btn.connect_clicked(move |_| {
            if let Some(u) = ui_en.upgrade() {
                u.ctx
                    .hub
                    .send(GuiCommand::ControlAsusiusd(ServiceAction::Enable));
            }
        });

        let save_idle = |u: &UiRefs| {
            let prev = u.idle_cfg.borrow().clone();
            let norm = |v: f64| -> u32 {
                let r = v.round().clamp(0.0, 3600.0) as u32;
                if r > 0 && r < 10 {
                    10
                } else {
                    r
                }
            };
            let bri_from_idx = |idx: u32| -> Option<u32> {
                match idx {
                    1..=4 => Some(idx - 1),
                    _ => None,
                }
            };
            let next = KbdIdleConfig {
                enabled: u.idle_sw.is_active(),
                ac_timeout_s: norm(u.idle_ac_spin.value()),
                battery_timeout_s: norm(u.idle_bat_spin.value()),
                ac_brightness: bri_from_idx(u.idle_ac_bri_row.selected()),
                battery_brightness: bri_from_idx(u.idle_bat_bri_row.selected()),
            };
            u.idle_ac_spin.set_sensitive(next.enabled);
            u.idle_bat_spin.set_sensitive(next.enabled);
            if next != prev {
                *u.idle_cfg.borrow_mut() = next.clone();
                u.ctx.hub.send(GuiCommand::PatchAppConfig {
                    patch: ConfigPatch::SetKbdIdle {
                        expected: Some(prev),
                        value: next,
                    },
                    reload_daemon: true,
                });
            }
        };
        let ui_i = Rc::downgrade(&ui);
        idle_sw.connect_active_notify(move |_| {
            let Some(u) = ui_i.upgrade() else { return };
            if !u.quiet_power.get() {
                save_idle(&u);
            }
        });
        for sp in [&idle_ac_spin, &idle_bat_spin] {
            let ui_i = Rc::downgrade(&ui);
            sp.connect_value_notify(move |_| {
                let Some(u) = ui_i.upgrade() else { return };
                if !u.quiet_power.get() {
                    save_idle(&u);
                }
            });
        }
        for combo in [&idle_ac_bri_row, &idle_bat_bri_row] {
            let ui_i = Rc::downgrade(&ui);
            combo.connect_selected_notify(move |_| {
                let Some(u) = ui_i.upgrade() else { return };
                if !u.quiet_power.get() {
                    save_idle(&u);
                }
            });
        }

        let save_ps = |u: &UiRefs| {
            let mut states = u.power_states.borrow().clone();
            if let Some(z) = states.first_mut() {
                z.boot = u.ps_boot_sw.is_active();
                z.awake = u.ps_awake_sw.is_active();
                z.sleep = u.ps_sleep_sw.is_active();
                z.shutdown = u.ps_shutdown_sw.is_active();
            }
            if !states.is_empty() {
                *u.power_states.borrow_mut() = states.clone();
                u.ctx.hub.send(GuiCommand::SetKbdPowerStates(states));
            }
        };
        for sw in [&ps_boot_sw, &ps_awake_sw, &ps_sleep_sw, &ps_shutdown_sw] {
            let ui_p = Rc::downgrade(&ui);
            sw.connect_active_notify(move |_| {
                let Some(u) = ui_p.upgrade() else { return };
                if !u.quiet_power.get() {
                    save_ps(&u);
                }
            });
        }

        ui.quiet_hw.set(false);
        ui.quiet_soft.set(false);
        ui.quiet_power.set(false);
        rebuild_soft_param_rows(&ui);
        sync_hw_widgets(&ui, false);
        sync_effect_source_visibility(&ui);

        Self {
            root: prefs_scroll_page(&[&g_prev, &g_bri, &g_moods, &ui.effect_grp, &g_power]),
            ui,
        }
    }
}

impl Drop for KeyboardPage {
    fn drop(&mut self) {
        stop_soft_timer(&self.ui);
    }
}

impl PageWidget for KeyboardPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ui.visible.set(true);
        self.ui.ctx.hub.send(GuiCommand::FetchKbdState);
        sync_soft_timer(&self.ui);
    }

    fn on_hidden(&mut self) {
        self.ui.visible.set(false);
        stop_soft_timer(&self.ui);
    }

    fn on_breakpoint(&mut self, level: u8) {
        let narrow = level >= 2;
        for (idx, btn) in self.ui.mood_flow_btns.iter().enumerate() {
            let vis = !narrow || idx < 2;
            if let Some(ch) = btn.parent() {
                ch.set_visible(vis);
            } else {
                btn.set_visible(vis);
            }
        }
        self.ui.mood_more_btn.set_visible(narrow);
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, _temp_unit: &str) {
        let mut s = self.ui.soft.borrow_mut();
        s.last_tele = Some(snap.clone());
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        let mut released = false;
        let hw_pending = {
            let mut s = self.ui.soft.borrow_mut();
            s.daemon_running = status.running;
            s.daemon_status = status.clone();
            if let Some(ref p_str) = status.profile {
                if let Ok(p) = Profile::parse(p_str) {
                    s.active_profile = Some(p);
                }
            }
            let fx = &status.effects;
            let err = if status.running {
                fx.error.clone()
            } else {
                None
            };
            if let Some(ref e) = err {
                if s.last_error.as_ref() != Some(e) {
                    (self.ui.ctx.toast)(&format!("Software effect: {e}"));
                }
            }
            s.last_error = err;

            if !fx.running && s.pending_hw_after_release.is_some() {
                released = true;
                s.pending_hw_after_release.take()
            } else {
                None
            }
        };

        if released {
            if let Some(eff) = hw_pending {
                self.ui.pending_hw_write.set(true);
                self.ui.ctx.hub.send(GuiCommand::SetKbdEffect(eff));
            }
        }

        // Update background service row & pill
        if status.running {
            set_pill_tone(&self.ui.svc_pill, "Running", "ok");
            self.ui.svc_btn.set_label("Stop");
        } else {
            set_pill_tone(&self.ui.svc_pill, "Stopped", "dim");
            self.ui.svc_btn.set_label("Start");
        }

        let fx = &status.effects;
        let mut sub = if !status.running {
            "Stopped. Effects, automation rules and update checks are paused; Apply starts the service.".to_string()
        } else if fx.error.is_some() {
            "The effect stopped on an error and is paused; it retries on its own. If it stays off, switch the effect Off and back on.".to_string()
        } else if let Some(ref wait) = fx.waiting {
            format!(
                "Showing {} · {wait}",
                fx.effect.as_deref().unwrap_or("effect")
            )
        } else if fx.running {
            let eff_id = fx.effect.as_deref().unwrap_or("");
            let title = SOFTWARE_EFFECTS
                .iter()
                .find(|m| m.id == eff_id)
                .map(|m| m.title.to_ascii_lowercase())
                .unwrap_or_else(|| eff_id.to_string());
            let mut txt = format!("Showing {title}");
            if fx.overridden {
                txt.push_str(" (set by a rule)");
            }
            if fx.backlight_off {
                txt.push_str(" · paused, backlight off");
            }
            txt
        } else {
            "Running · keyboard in hardware mode".to_string()
        };
        if status.running {
            sub.push_str(". Stop also pauses automation rules and background update checks.");
        }
        self.ui.svc_row.set_subtitle(&esc(&sub));

        let hw = if status.running
            && fx.running
            && fx.effect.as_deref() == Some("gradient")
            && self.ui.form.borrow().blend
        {
            "Breathe with Two colours: asusiusd fades Colour 1 – Colour 2; the firmware Breathe returns when effects are Off."
        } else if status.running && fx.running && fx.overridden {
            "A rule currently overrides keyboard lighting; applying hardware mode clears the manual software effect, not the rule."
        } else if status.running && fx.running {
            "Paused while a software effect runs; it turns off the active effect when you click Apply."
        } else {
            HW_NOTE
        };
        *self.ui.hw_note.borrow_mut() = hw.to_string();
        describe_hw(&self.ui);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::ActionOk(msg) = ev {
            if msg == "Keyboard hardware effect applied" {
                self.ui.pending_hw_write.set(false);
            } else if msg == "Saved" || msg.starts_with("Saved ·") {
                self.ui.pending_soft_write.set(false);
            }
            return;
        }
        if let GuiEvent::ActionErr(_) = ev {
            let had_hw = self.ui.pending_hw_write.replace(false);
            let had_soft = self.ui.pending_soft_write.replace(false);
            if had_hw || had_soft {
                // Roll back optimistic local state by re-reading actual hardware + config.
                self.ui.ctx.hub.send(GuiCommand::FetchKbdState);
            }
            return;
        }
        if let GuiEvent::IpcPush(ipc_ev) = ev {
            if ipc_ev.event == asusius_core::ipc::IpcEventKind::ProfileChanged {
                if let Some(p) = ipc_ev
                    .data
                    .get("profile")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Profile::parse(s).ok())
                {
                    self.ui.soft.borrow_mut().active_profile = Some(p);
                }
            }
            return;
        }
        if let GuiEvent::KbdStateLoaded {
            brightness,
            rgb,
            power_states,
            config,
        } = ev
        {
            self.ui.quiet_power.set(true);
            *self.ui.idle_cfg.borrow_mut() = config.kbd_idle.clone();
            self.ui.idle_sw.set_active(config.kbd_idle.enabled);
            self.ui
                .idle_ac_spin
                .set_value(f64::from(config.kbd_idle.ac_timeout_s));
            self.ui
                .idle_bat_spin
                .set_value(f64::from(config.kbd_idle.battery_timeout_s));
            self.ui.idle_ac_spin.set_sensitive(config.kbd_idle.enabled);
            self.ui.idle_bat_spin.set_sensitive(config.kbd_idle.enabled);
            self.ui
                .idle_ac_bri_row
                .set_selected(config.kbd_idle.ac_brightness.map_or(0, |v| (v + 1).min(4)));
            self.ui.idle_bat_bri_row.set_selected(
                config
                    .kbd_idle
                    .battery_brightness
                    .map_or(0, |v| (v + 1).min(4)),
            );
            match power_states.as_deref() {
                Some(states) if !states.is_empty() => {
                    *self.ui.power_states.borrow_mut() = states.to_vec();
                    let z = &states[0];
                    self.ui.ps_boot_sw.set_active(z.boot);
                    self.ui.ps_awake_sw.set_active(z.awake);
                    self.ui.ps_sleep_sw.set_active(z.sleep);
                    self.ui.ps_shutdown_sw.set_active(z.shutdown);
                    self.ui.ps_boot_sw.set_visible(true);
                    self.ui.ps_awake_sw.set_visible(true);
                    self.ui.ps_sleep_sw.set_visible(true);
                    self.ui.ps_shutdown_sw.set_visible(true);
                }
                _ => {
                    self.ui.power_states.borrow_mut().clear();
                    self.ui.ps_boot_sw.set_visible(false);
                    self.ui.ps_awake_sw.set_visible(false);
                    self.ui.ps_sleep_sw.set_visible(false);
                    self.ui.ps_shutdown_sw.set_visible(false);
                }
            }
            self.ui.quiet_power.set(false);
            // Brightness buttons (hide levels exceeding max_brightness)
            self.ui.quiet_hw.set(true);
            let cur_bri = brightness.0.min(3);
            let max_bri = brightness.1.min(3);
            self.ui.brightness.set(cur_bri);
            for (i, b) in self.ui.bri_btns.iter().enumerate() {
                b.set_visible(i as u32 <= max_bri);
            }
            if let Some(btn) = self.ui.bri_btns.get(cur_bri as usize) {
                btn.set_active(true);
            }
            self.ui.bri_row.set_sensitive(true);
            self.ui.quiet_hw.set(false);

            // Software config hydration (preserving all effect maps in config.effects.params)
            {
                self.ui.quiet_soft.set(true);
                let mut s = self.ui.soft.borrow_mut();
                s.config = (**config).clone();
                s.selected = config.effects.active.clone();
                s.fps = config.effects.fps;
                s.smoothing_s = config.effects.smoothing_s;
                s.notif_enabled = config.effects.notifications.enabled;
                s.notif_colour = parse_hex_color_rgb(&config.effects.notifications.colour)
                    .unwrap_or([255, 255, 255]);
                s.notif_duration_ms = config.effects.notifications.duration_ms;
                for fx in SOFTWARE_EFFECTS {
                    let mut m = default_params_map(fx.id);
                    if let Some(obj) = config.effects.params.get(fx.id).and_then(|v| v.as_object())
                    {
                        for (k, v) in obj {
                            m.insert(k.clone(), v.clone());
                        }
                    }
                    s.values.insert(fx.id.to_string(), m);
                }
                let sel_idx = s
                    .selected
                    .as_deref()
                    .and_then(|id| SOFTWARE_EFFECTS.iter().position(|fx| fx.id == id))
                    .map(|i| i + 1)
                    .unwrap_or(0);
                self.ui.soft_pick.set_selected(sel_idx as u32);
                self.ui
                    .soft_smooth_row
                    .set_value(config.effects.smoothing_s);
                self.ui
                    .soft_fps_row
                    .set_value(f64::from(config.effects.fps));
                self.ui
                    .soft_flash_sw
                    .set_active(config.effects.notifications.enabled);
                self.ui
                    .soft_flash_col_btn
                    .set_rgba(&rgba_from_rgb(s.notif_colour));
                self.ui
                    .soft_flash_dur_row
                    .set_value(f64::from(config.effects.notifications.duration_ms));
                self.ui.quiet_soft.set(false);
            }
            rebuild_soft_param_rows(&self.ui);
            self.ui.soft_dirty.set(false);

            // Hardware state hydration
            if let Some(st) = rgb {
                self.ui.hw_online.set(true);
                self.ui.hw_err_active.set(false);
                self.ui.preview.widget().set_opacity(1.0);
                set_hw_rows_sensitive(&self.ui, true);
                {
                    let mut f = self.ui.form.borrow_mut();
                    f.load(Some(st), config);
                    self.ui.quiet_hw.set(true);
                    let mode_names: Vec<&str> = f
                        .modes
                        .iter()
                        .map(|&m| aura_mode_name(m).unwrap_or("Effect"))
                        .collect();
                    self.ui
                        .mode_dd
                        .set_model(Some(&gtk4::StringList::new(&mode_names)));
                    if let Some(pos) = f.modes.iter().position(|&m| m == f.current.mode) {
                        self.ui.mode_dd.set_selected(pos as u32);
                    }
                    self.ui.blend_row.set_active(f.blend);
                    self.ui.quiet_hw.set(false);
                }
                sync_hw_widgets(&self.ui, false);
            } else {
                self.ui.hw_online.set(false);
                self.ui.hw_err_active.set(true);
                set_hw_rows_sensitive(&self.ui, false);
                self.ui.fx_err.set_subtitle(
                    "Not available right now: neither kbd_rgb_mode sysfs nor optional asusd responded, so hardware keyboard effects cannot be read.",
                );
                self.ui.preview.widget().set_opacity(0.4);
                show_hw_preview(&self.ui, false);
                sync_effect_source_visibility(&self.ui);
            }
        }
    }
}

fn set_hw_rows_sensitive(ui: &Rc<UiRefs>, sensitive: bool) {
    ui.mode_dd.set_sensitive(sensitive);
    ui.blend_row.set_sensitive(sensitive);
    ui.palette_row.set_sensitive(sensitive);
    ui.c1_row.set_sensitive(sensitive);
    ui.c2_row.set_sensitive(sensitive);
    ui.speed_row.set_sensitive(sensitive);
    ui.dir_row.set_sensitive(sensitive);
}

fn on_hw_edit(ui: &Rc<UiRefs>) {
    if ui.quiet_hw.get() {
        return;
    }
    {
        let mut f = ui.form.borrow_mut();
        f.current.colour1 = rgb_from_rgba(&ui.c1_btn.rgba());
        f.current.colour2 = rgb_from_rgba(&ui.c2_btn.rgba());
        let spd_idx = ui.speed_row.selected() as usize;
        f.current.speed = f.encode_speed(spd_idx);
        f.current.direction = DIRECTIONS
            .get(ui.dir_row.selected() as usize)
            .map(|(_, d)| *d)
            .unwrap_or(0);
    }
    sync_hw_widgets(ui, true);
}

fn sync_hw_widgets(ui: &Rc<UiRefs>, preview_hw: bool) {
    let (eff, ctl, blend, dirty) = {
        let f = ui.form.borrow();
        let ctl = kbd_controls(f.current.mode, f.device_type, f.blend);
        (f.current.clone(), ctl, f.blend, f.dirty())
    };
    ui.quiet_hw.set(true);
    ui.c1_btn.set_rgba(&rgba_from_rgb(eff.colour1));
    ui.c2_btn.set_rgba(&rgba_from_rgb(eff.colour2));
    ui.speed_row.set_selected(speed_index(eff.speed) as u32);
    ui.dir_row
        .set_selected((eff.direction as usize).min(DIRECTIONS.len() - 1) as u32);
    ui.blend_row.set_active(blend);
    ui.quiet_hw.set(false);

    ui.mode_dd.set_subtitle(&esc(ctl.summary));
    ui.c1_row.set_title(ctl.colour1_title);
    ui.swatch.widget().set_visible(eff.mode != 0);
    let _ = (ctl, dirty);

    sync_effect_source_visibility(ui);
    show_hw_preview(ui, preview_hw);
}

fn sync_effect_source_visibility(ui: &Rc<UiRefs>) {
    let show_soft = ui.source_soft_btn.is_active();
    let (ctl, hw_dirty) = {
        let f = ui.form.borrow();
        (
            kbd_controls(f.current.mode, f.device_type, f.blend),
            f.dirty(),
        )
    };
    ui.mode_dd.set_visible(!show_soft);
    ui.c1_row.set_visible(!show_soft && ctl.colour1);
    ui.c2_row.set_visible(!show_soft && ctl.colour2);
    ui.blend_row.set_visible(!show_soft && ctl.blend);
    ui.palette_row.set_visible(!show_soft && ctl.palettes);
    ui.speed_row.set_visible(!show_soft && ctl.speed);
    ui.dir_row.set_visible(!show_soft && ctl.direction);
    ui.fx_err.set_visible(!show_soft && ui.hw_err_active.get());

    let soft_sel = ui.soft.borrow().selected.clone();
    let soft_active = soft_sel.is_some();
    let has_soft_note = soft_sel.as_deref().and_then(effect_note).is_some();
    ui.soft_desc_row.set_visible(show_soft);
    ui.soft_pick.set_visible(show_soft);
    ui.soft_note.set_visible(show_soft && has_soft_note);
    for w in ui.soft_param_rows.borrow().iter() {
        w.set_visible(show_soft);
    }
    ui.soft_prev_row.set_visible(show_soft && soft_active);
    ui.soft_adv_exp.set_visible(show_soft);
    ui.svc_row.set_visible(show_soft);

    let can_apply = if show_soft {
        ui.soft_dirty.get()
    } else {
        hw_dirty && ui.hw_online.get()
    };
    ui.apply_effect_btn.set_sensitive(can_apply);
    describe_hw(ui);
}

fn describe_hw(ui: &Rc<UiRefs>) {
    if ui.source_soft_btn.is_active() {
        ui.effect_grp
            .set_description(Some("Runs via the background service."));
        return;
    }
    let base = ui.hw_note.borrow().clone();
    let soft_active = ui.soft.borrow().selected.is_some();
    let breathe = {
        let f = ui.form.borrow();
        kbd_controls(f.current.mode, f.device_type, f.blend).breathe
    };
    let note = if base == HW_NOTE && soft_active {
        "Paused while a software effect is selected; switch to Software › Off to resume firmware lighting.".to_string()
    } else if breathe == "blend" && base == HW_NOTE {
        "The firmware breathes Colour 1; Two colours adds the fade to Colour 2 in software."
            .to_string()
    } else {
        base
    };
    ui.effect_grp.set_description(Some(&esc(&note)));
}

fn sync_hud_pill(ui: &UiRefs, rgb: [u8; 3], bri: u32, effect_label: Option<&str>) {
    let bri_lbl = BRIGHTNESS_NAMES
        .get(bri.min(3) as usize)
        .copied()
        .unwrap_or("High");
    if bri == 0 {
        set_pill_tone(&ui.hud_pill, "Off", "dim");
        return;
    }
    let hex = format_hex_rgb(rgb).to_ascii_uppercase();
    let txt = match effect_label {
        Some(lbl) => format!("{bri_lbl} · {lbl}"),
        None => format!("{bri_lbl} · {hex}"),
    };
    set_pill_tone(&ui.hud_pill, &txt, "accent");
}

fn show_hw_preview(ui: &Rc<UiRefs>, preview_hw: bool) {
    let (eff, breathe) = {
        let f = ui.form.borrow();
        let ctl = kbd_controls(f.current.mode, f.device_type, f.blend);
        (f.current.clone(), ctl.breathe)
    };
    let bri = ui.brightness.get();
    ui.swatch.set_effect(&eff, bri, breathe);
    let soft_active = ui.soft.borrow().selected.is_some();
    if preview_hw || !soft_active {
        ui.preview.set_effect(&eff, bri, breathe);
        let mode_lbl = match eff.mode {
            0 => None,
            1 => Some("Breathe"),
            2 => Some("Color Cycle"),
            3 => Some("Rainbow"),
            10 => Some("Pulse"),
            _ => Some("Hardware Aura"),
        };
        sync_hud_pill(ui, eff.colour1, bri, mode_lbl);
    }
}

fn apply_hardware(ui: &Rc<UiRefs>) {
    let (eff, use_blend_soft, si) = {
        let mut f = ui.form.borrow_mut();
        let eff = f.current.clone();
        let ctl = kbd_controls(eff.mode, f.device_type, f.blend);
        let use_soft = ctl.blend && f.blend;
        let si = speed_index(eff.speed);
        f.saved = Some(eff.clone());
        f.saved_blend = f.blend;
        f.builtins.insert(eff.mode, eff.clone());
        f.drafts.remove(&eff.mode);
        (eff, use_soft, si)
    };

    if use_blend_soft {
        // TUF 2-colour Breathe software-gradient bridge: apply Breathe firmware + gradient effect
        ui.pending_hw_write.set(true);
        ui.ctx.hub.send(GuiCommand::SetKbdEffect(eff.clone()));
        let (prev_fx, next_fx, need_start) = {
            let mut s = ui.soft.borrow_mut();
            let mut grad = s
                .values
                .get("gradient")
                .cloned()
                .unwrap_or_else(|| default_params_map("gradient"));
            grad.insert("colour1".into(), Value::String(format_hex_rgb(eff.colour1)));
            grad.insert("colour2".into(), Value::String(format_hex_rgb(eff.colour2)));
            grad.insert("period".into(), Value::from(BREATHE_PERIODS[si]));
            grad.insert("dip".into(), Value::from(GRADIENT_DIP));
            s.values.insert("gradient".into(), grad.clone());
            s.selected = Some("gradient".into());

            let prev = s.config.effects.clone();
            let mut cfg = s.config.clone();
            cfg.effects.active = Some("gradient".into());
            let merged = cfg
                .effects
                .params
                .entry("gradient".to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(obj) = merged.as_object_mut() {
                for (k, v) in grad {
                    obj.insert(k, v);
                }
            }
            let next = cfg.effects.clone();
            s.config = cfg;
            (prev, next, !s.daemon_running)
        };
        ui.quiet_soft.set(true);
        if let Some(pos) = SOFTWARE_EFFECTS.iter().position(|fx| fx.id == "gradient") {
            ui.soft_pick.set_selected((pos + 1) as u32);
        }
        ui.quiet_soft.set(false);
        rebuild_soft_param_rows(ui);

        ui.ctx.hub.send(GuiCommand::PatchAppConfig {
            patch: ConfigPatch::SetEffects {
                expected: Some(prev_fx),
                value: next_fx,
            },
            reload_daemon: true,
        });
        if need_start {
            ui.ctx
                .hub
                .send(GuiCommand::ControlAsusiusd(ServiceAction::Start));
        }
        (ui.ctx.toast)("Breathe: Colour 1 – Colour 2 on");
    } else {
        // Release software effect back to hardware if running or configured
        let (need_release, fx_patch_opt, wait_for_daemon) = {
            let mut s = ui.soft.borrow_mut();
            let daemon_fx_running = s.daemon_running && s.daemon_status.effects.running;
            let cfg_active = s.config.effects.active.is_some() || s.selected.is_some();
            if daemon_fx_running || cfg_active {
                s.selected = None;
                let prev = s.config.effects.clone();
                let mut cfg = s.config.clone();
                cfg.effects.active = None;
                let next = cfg.effects.clone();
                s.config = cfg;
                if daemon_fx_running {
                    s.pending_hw_after_release = Some(eff.clone());
                }
                (true, Some((prev, next)), daemon_fx_running)
            } else {
                (false, None, false)
            }
        };
        if need_release {
            ui.quiet_soft.set(true);
            ui.soft_pick.set_selected(0);
            ui.quiet_soft.set(false);
            rebuild_soft_param_rows(ui);
            if let Some((prev_fx, next_fx)) = fx_patch_opt {
                ui.ctx.hub.send(GuiCommand::PatchAppConfig {
                    patch: ConfigPatch::SetEffects {
                        expected: Some(prev_fx),
                        value: next_fx,
                    },
                    reload_daemon: true,
                });
            }
            if !wait_for_daemon {
                ui.pending_hw_write.set(true);
                ui.ctx.hub.send(GuiCommand::SetKbdEffect(eff));
            }
        } else {
            ui.pending_hw_write.set(true);
            ui.ctx.hub.send(GuiCommand::SetKbdEffect(eff));
        }
    }
    sync_hw_widgets(ui, true);
}

fn rebuild_soft_param_rows(ui: &Rc<UiRefs>) {
    {
        let mut rows = ui.soft_param_rows.borrow_mut();
        for w in rows.drain(..) {
            ui.effect_grp.remove(&w);
        }
    }
    let selected = ui.soft.borrow().selected.clone();

    if let Some(ref fx_id) = selected {
        if let Some(meta) = SOFTWARE_EFFECTS.iter().find(|m| m.id == fx_id) {
            ui.soft_pick.set_subtitle(&esc(meta.description));
            ui.soft_pick.set_tooltip_text(Some(meta.title));
        }
        // Remove trailing fixed rows, append parameter rows, then re-append fixed rows cleanly
        let fixed: [gtk4::Widget; 4] = [
            ui.soft_note.clone().upcast(),
            ui.soft_prev_row.clone().upcast(),
            ui.soft_adv_exp.clone().upcast(),
            ui.svc_row.clone().upcast(),
        ];
        for w in &fixed {
            ui.effect_grp.remove(w);
        }

        let mut added = Vec::new();
        if fx_id == "gradient" {
            let pal_row = adw::ActionRow::new();
            pal_row.set_title("Palette");
            pal_row.set_subtitle("Sets Colour 1 and Colour 2");
            let ui_p = Rc::downgrade(ui);
            let pbox = palette_buttons(move |idx| {
                let Some(u) = ui_p.upgrade() else { return };
                if let Some(&(_, a, b)) = PALETTES.get(idx) {
                    {
                        let mut s = u.soft.borrow_mut();
                        let m = s
                            .values
                            .entry("gradient".into())
                            .or_insert_with(|| default_params_map("gradient"));
                        m.insert("colour1".into(), Value::String(format_hex_rgb(a)));
                        m.insert("colour2".into(), Value::String(format_hex_rgb(b)));
                    }
                    rebuild_soft_param_rows(&u);
                }
            });
            pal_row.add_suffix(&pbox);
            ui.effect_grp.add(&pal_row);
            added.push(pal_row.upcast());
        }

        let cur_vals = ui
            .soft
            .borrow()
            .values
            .get(fx_id)
            .cloned()
            .unwrap_or_else(|| default_params_map(fx_id));

        let color_dialog = ui.color_dialog.clone();
        for spec in effect_params_spec(fx_id) {
            let row = build_param_row(ui, fx_id, spec, cur_vals.get(spec.key), &color_dialog);
            ui.effect_grp.add(&row);
            added.push(row);
        }
        *ui.soft_param_rows.borrow_mut() = added;

        if let Some((title, note)) = effect_note(fx_id) {
            ui.soft_note.set_title(title);
            ui.soft_note.set_subtitle(&esc(note));
            ui.soft_note.set_visible(true);
        } else {
            ui.soft_note.set_visible(false);
        }

        for w in &fixed {
            ui.effect_grp.add(w);
        }
    } else {
        ui.soft_pick
            .set_subtitle("The keyboard runs its built-in effect");
        ui.soft_pick.set_tooltip_text(Some("Off"));
        ui.soft_note.set_visible(false);
    }

    let active = selected.is_some();
    ui.soft_flash_sw.set_sensitive(active);
    ui.soft_flash_col_row.set_sensitive(active);
    ui.soft_flash_dur_row.set_sensitive(active);
    ui.soft_prev_row.set_visible(active);
    on_soft_edited(ui);
    sync_effect_source_visibility(ui);
}

fn build_param_row(
    ui: &Rc<UiRefs>,
    fx_id: &str,
    spec: &ParamSpec,
    cur: Option<&Value>,
    color_dialog: &gtk4::ColorDialog,
) -> gtk4::Widget {
    let fx_name = fx_id.to_string();
    let key_name = spec.key.to_string();
    match spec.kind {
        ParamKind::Colour(def_hex) => {
            let rgb = cur
                .and_then(|v| v.as_str())
                .and_then(parse_hex_color_rgb)
                .or_else(|| parse_hex_color_rgb(def_hex))
                .unwrap_or([158, 42, 71]);
            let btn = gtk4::ColorDialogButton::new(Some(color_dialog.clone()));
            btn.set_rgba(&rgba_from_rgb(rgb));
            btn.set_valign(gtk4::Align::Center);
            let ui_w = Rc::downgrade(ui);
            btn.connect_rgba_notify(move |b| {
                let Some(u) = ui_w.upgrade() else { return };
                if u.quiet_soft.get() {
                    return;
                }
                let hex = format_hex_rgb(rgb_from_rgba(&b.rgba()));
                u.soft
                    .borrow_mut()
                    .values
                    .entry(fx_name.clone())
                    .or_default()
                    .insert(key_name.clone(), Value::String(hex));
                on_soft_edited(&u);
            });
            let row = adw::ActionRow::new();
            row.set_title(spec.label);
            row.add_suffix(&btn);
            row.upcast()
        }
        ParamKind::Bool(def_b) => {
            let val = cur.and_then(|v| v.as_bool()).unwrap_or(def_b);
            let row = adw::SwitchRow::new();
            row.set_title(spec.label);
            row.set_active(val);
            let ui_w = Rc::downgrade(ui);
            row.connect_active_notify(move |r| {
                let Some(u) = ui_w.upgrade() else { return };
                if u.quiet_soft.get() {
                    return;
                }
                u.soft
                    .borrow_mut()
                    .values
                    .entry(fx_name.clone())
                    .or_default()
                    .insert(key_name.clone(), Value::Bool(r.is_active()));
                on_soft_edited(&u);
            });
            row.upcast()
        }
        ParamKind::Choice(choices, def_c) => {
            let val = cur.and_then(|v| v.as_str()).unwrap_or(def_c);
            let labels: Vec<String> = choices
                .iter()
                .map(|c| {
                    if c.len() <= 3 {
                        c.to_ascii_uppercase()
                    } else {
                        let mut ch = c.chars();
                        match ch.next() {
                            Some(f) => format!("{}{}", f.to_uppercase(), ch.as_str()),
                            None => String::new(),
                        }
                    }
                })
                .collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let row = adw::ComboRow::new();
            row.set_title(spec.label);
            row.set_model(Some(&gtk4::StringList::new(&refs)));
            let sel = choices.iter().position(|&c| c == val).unwrap_or(0);
            row.set_selected(sel as u32);
            let ui_w = Rc::downgrade(ui);
            row.connect_selected_notify(move |r| {
                let Some(u) = ui_w.upgrade() else { return };
                if u.quiet_soft.get() {
                    return;
                }
                if let Some(&ch) = choices.get(r.selected() as usize) {
                    u.soft
                        .borrow_mut()
                        .values
                        .entry(fx_name.clone())
                        .or_default()
                        .insert(key_name.clone(), Value::String(ch.to_string()));
                    on_soft_edited(&u);
                }
            });
            row.upcast()
        }
        ParamKind::Int(def_i, lo, hi, step) => {
            let val = cur
                .and_then(|v| v.as_i64())
                .unwrap_or(i64::from(def_i))
                .clamp(i64::from(lo), i64::from(hi));
            let row = adw::SpinRow::with_range(f64::from(lo), f64::from(hi), f64::from(step));
            row.set_title(spec.label);
            row.set_value(val as f64);
            let ui_w = Rc::downgrade(ui);
            row.connect_value_notify(move |r| {
                let Some(u) = ui_w.upgrade() else { return };
                if u.quiet_soft.get() {
                    return;
                }
                u.soft
                    .borrow_mut()
                    .values
                    .entry(fx_name.clone())
                    .or_default()
                    .insert(key_name.clone(), json!(r.value().round() as i64));
                on_soft_edited(&u);
            });
            row.upcast()
        }
        ParamKind::Float(def_f, lo, hi, step) => {
            let val = cur
                .and_then(|v| v.as_f64())
                .filter(|x| x.is_finite())
                .unwrap_or(def_f)
                .clamp(lo, hi);
            let row = adw::SpinRow::with_range(lo, hi, step);
            row.set_title(spec.label);
            row.set_digits(if step < 0.1 { 2 } else { 1 });
            row.set_value(val);
            let ui_w = Rc::downgrade(ui);
            row.connect_value_notify(move |r| {
                let Some(u) = ui_w.upgrade() else { return };
                if u.quiet_soft.get() {
                    return;
                }
                let rounded = (r.value() * 100.0).round() / 100.0;
                u.soft
                    .borrow_mut()
                    .values
                    .entry(fx_name.clone())
                    .or_default()
                    .insert(key_name.clone(), json!(rounded));
                on_soft_edited(&u);
            });
            row.upcast()
        }
    }
}

fn on_soft_edited(ui: &Rc<UiRefs>) {
    let dirty = {
        let mut s = ui.soft.borrow_mut();
        s.gate.wake();
        let active_match = s.config.effects.active == s.selected;
        let notif_match = s.config.effects.notifications.enabled == s.notif_enabled
            && parse_hex_color_rgb(&s.config.effects.notifications.colour)
                .unwrap_or([255, 255, 255])
                == s.notif_colour
            && s.config.effects.notifications.duration_ms == s.notif_duration_ms;
        let timing_match = (s.config.effects.smoothing_s - s.smoothing_s).abs() < 1e-4
            && s.config.effects.fps == s.fps;
        let params_match = match s.selected {
            None => true,
            Some(ref id) => {
                let mut saved_m = default_params_map(id);
                if let Some(obj) = s.config.effects.params.get(id).and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        saved_m.insert(k.clone(), v.clone());
                    }
                }
                let mut cur_m = default_params_map(id);
                if let Some(cur_o) = s.values.get(id) {
                    for (k, v) in cur_o {
                        cur_m.insert(k.clone(), v.clone());
                    }
                }
                saved_m == cur_m
            }
        };
        !(active_match && notif_match && timing_match && params_match)
    };
    ui.soft_test_flash
        .set_visible(ui.soft.borrow().selected.is_some());
    ui.soft_dirty.set(dirty);
    if ui.source_soft_btn.is_active() {
        ui.apply_effect_btn.set_sensitive(dirty);
    }
    render_soft_frame(ui);
    sync_soft_timer(ui);
}

fn apply_software(ui: &Rc<UiRefs>) {
    let (prev_fx, next_fx, start_daemon, title) = {
        let mut s = ui.soft.borrow_mut();
        let prev = s.config.effects.clone();
        let mut cfg = s.config.clone();
        cfg.effects.active = s.selected.clone();
        cfg.effects.fps = s.fps.clamp(1, 60);
        cfg.effects.smoothing_s = s.smoothing_s.clamp(0.0, 5.0);
        cfg.effects.notifications.enabled = s.notif_enabled;
        cfg.effects.notifications.colour = format_hex_rgb(s.notif_colour);
        cfg.effects.notifications.duration_ms = s.notif_duration_ms.clamp(200, 5000);

        // Preserve unrelated effect keys in config.effects.params!
        if let Some(ref fx_id) = s.selected {
            if let Some(cur_map) = s.values.get(fx_id).cloned() {
                let entry = cfg
                    .effects
                    .params
                    .entry(fx_id.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(obj) = entry.as_object_mut() {
                    for (k, v) in cur_map {
                        obj.insert(k, v);
                    }
                } else {
                    *entry = Value::Object(cur_map);
                }
            }
        }
        let next = cfg.effects.clone();
        s.config = cfg;
        let title = s
            .selected
            .as_deref()
            .and_then(|id| SOFTWARE_EFFECTS.iter().find(|m| m.id == id))
            .map(|m| m.title)
            .unwrap_or("Hardware effect");
        let need_start = s.selected.is_some() && !s.daemon_running;
        (prev, next, need_start, title)
    };

    ui.soft_dirty.set(false);
    if ui.source_soft_btn.is_active() {
        ui.apply_effect_btn.set_sensitive(false);
    }
    ui.pending_soft_write.set(true);
    ui.ctx.hub.send(GuiCommand::PatchAppConfig {
        patch: ConfigPatch::SetEffects {
            expected: Some(prev_fx),
            value: next_fx,
        },
        reload_daemon: true,
    });
    if start_daemon {
        ui.ctx
            .hub
            .send(GuiCommand::ControlAsusiusd(ServiceAction::Start));
    }
    if title == "Hardware effect" {
        (ui.ctx.toast)("Software effects off — hardware mode restored");
        ui.ctx.hub.send(GuiCommand::FetchKbdState);
    } else {
        (ui.ctx.toast)(&format!("{title} on"));
    }
}

fn apply_aura_mood(ui: &Rc<UiRefs>, mood: AuraMoodSpec) {
    let bri = mood.brightness.min(3);
    let rgb = parse_hex_color_rgb(mood.colour).unwrap_or([158, 42, 71]);
    ui.quiet_hw.set(true);
    ui.brightness.set(bri);
    if let Some(b) = ui.bri_btns.get(bri as usize) {
        b.set_active(true);
    }
    ui.quiet_hw.set(false);
    ui.ctx.hub.send(GuiCommand::SetKbdBrightness(bri));

    let next_soft = mood.effect.map(ToString::to_string);
    {
        let mut s = ui.soft.borrow_mut();
        s.selected = next_soft.clone();
        if let Some(ref eff_id) = next_soft {
            if eff_id == "accent" {
                let m = s
                    .values
                    .entry("accent".into())
                    .or_insert_with(|| default_params_map("accent"));
                m.insert("colour".into(), Value::String(mood.colour.into()));
                m.insert("breathe".into(), Value::Bool(false));
            }
        }
    }

    let soft_idx = next_soft
        .as_deref()
        .and_then(|id| SOFTWARE_EFFECTS.iter().position(|fx| fx.id == id))
        .map(|i| (i + 1) as u32)
        .unwrap_or(0);
    ui.quiet_soft.set(true);
    ui.soft_pick.set_selected(soft_idx);
    ui.quiet_soft.set(false);
    rebuild_soft_param_rows(ui);

    ui.preview.set_rgb(rgb, bri);
    sync_hud_pill(
        ui,
        rgb,
        bri,
        if mood.effect.is_some() {
            Some(mood.title)
        } else {
            None
        },
    );
    if mood.effect.is_some() {
        ui.source_soft_btn.set_active(true);
    } else {
        ui.source_hw_btn.set_active(true);
    }
    // Patch config and reload daemon first so any running effect stops before hardware write.
    apply_software(ui);
    if mood.effect == Some("accent") && !ui.soft.borrow().daemon_running {
        let mut f = ui.form.borrow_mut();
        f.current.mode = 0;
        f.current.colour1 = rgb;
        let hw_eff = f.current.clone();
        drop(f);
        ui.pending_hw_write.set(true);
        ui.ctx.hub.send(GuiCommand::SetKbdEffect(hw_eff));
    }
    (ui.ctx.toast)(&format!("Applied {} preset", mood.title));
}

fn render_soft_frame(ui: &Rc<UiRefs>) {
    let bri = ui.brightness.get();
    let (active_id, rgb_opt) = {
        let mut s = ui.soft.borrow_mut();
        let now_s = s.t0.elapsed().as_secs_f64();
        let flash_on = now_s < s.flash_until;
        let sel = s.selected.clone();
        let col = if flash_on {
            let total = (f64::from(s.notif_duration_ms.clamp(200, 5000)) / 1000.0).max(0.2);
            let rem = (s.flash_until - now_s).max(0.0);
            let phase = ((total - rem) / total) * 2.0;
            let k = (PI * (phase % 1.0)).sin().max(0.0);
            let c = s.notif_colour;
            Some([
                (f64::from(c[0]) * k).round() as u8,
                (f64::from(c[1]) * k).round() as u8,
                (f64::from(c[2]) * k).round() as u8,
            ])
        } else if let Some(ref fx_id) = sel {
            let vals = s
                .values
                .get(fx_id)
                .cloned()
                .unwrap_or_else(|| default_params_map(fx_id));
            Some(eval_software_rgb(
                fx_id,
                &vals,
                s.last_tele.as_ref(),
                s.active_profile,
                now_s,
            ))
        } else {
            None
        };
        if col.is_some() {
            s.gate.wake();
        }
        (sel, col)
    };

    if let Some(rgb) = rgb_opt {
        ui.soft_swatch.set_rgb(rgb);
        ui.soft_hex
            .set_text(&format_hex_rgb(rgb).to_ascii_uppercase());
        ui.preview.set_effect(
            &KbdEffect {
                mode: 0,
                colour1: rgb,
                ..KbdEffect::default()
            },
            bri,
            "alternate",
        );
        sync_hud_pill(ui, rgb, bri, active_id.as_deref());
    } else if active_id.is_none() {
        show_hw_preview(ui, false);
    }
}

fn stop_soft_timer(ui: &Rc<UiRefs>) {
    if let Some(id) = ui.timer.borrow_mut().take() {
        id.remove();
    }
}

fn sync_soft_timer(ui: &Rc<UiRefs>) {
    let want = ui.visible.get() && {
        let s = ui.soft.borrow();
        s.selected.is_some() || s.t0.elapsed().as_secs_f64() < s.flash_until
    };
    let has = ui.timer.borrow().is_some();
    if want && !has {
        arm_soft_timer(ui);
    } else if !want && has {
        stop_soft_timer(ui);
    }
}

fn arm_soft_timer(ui: &Rc<UiRefs>) {
    stop_soft_timer(ui);
    let ui_w = Rc::downgrade(ui);
    let id = glib::timeout_add_local(std::time::Duration::from_millis(66), move || {
        let Some(u) = ui_w.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if !u.visible.get() {
            u.timer.borrow_mut().take();
            return glib::ControlFlow::Break;
        }
        let still_needed = {
            let s = u.soft.borrow();
            s.selected.is_some() || s.t0.elapsed().as_secs_f64() < s.flash_until
        };
        if !still_needed {
            u.timer.borrow_mut().take();
            return glib::ControlFlow::Break;
        }
        render_soft_frame(&u);
        glib::ControlFlow::Continue
    });
    *ui.timer.borrow_mut() = Some(id);
}
