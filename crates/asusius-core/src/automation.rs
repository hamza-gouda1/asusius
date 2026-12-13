// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

//! Canonical automation rule model matching `f532e93:automation/rules.py`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::{AsusiusError, Result};
use crate::models::{validate_charge_limit, Profile};

pub const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
pub const TRIGGER_TYPES: [&str; 5] = ["power", "battery", "app", "schedule", "profile"];
pub const ACTION_TYPES: [&str; 9] = [
    "profile",
    "kbd_colour",
    "kbd_effect",
    "kbd_brightness",
    "charge_limit",
    "panel_overdrive",
    "ppd",
    "effect",
    "refresh_rate",
];
pub const PPD_NAMES: [&str; 3] = ["power-saver", "balanced", "performance"];

pub fn slugify_rule_id(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(40));
    let mut prev_dash = true;
    for ch in text.chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_ascii_alphanumeric() {
            out.push(low);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "rule".to_string()
    } else {
        trimmed
    }
}

pub fn parse_hhmm(text: &str, where_field: &str) -> Result<u32> {
    let t = text.trim();
    let Some((h_s, m_s)) = t.split_once(':') else {
        return Err(AsusiusError::Validation(format!(
            "{where_field}: {text:?} is not HH:MM"
        )));
    };
    if h_s.is_empty() || h_s.len() > 2 || m_s.len() != 2 {
        return Err(AsusiusError::Validation(format!(
            "{where_field}: {text:?} is not HH:MM"
        )));
    }
    let h: u32 = h_s
        .parse()
        .map_err(|_| AsusiusError::Validation(format!("{where_field}: {text:?} is not HH:MM")))?;
    let m: u32 = m_s
        .parse()
        .map_err(|_| AsusiusError::Validation(format!("{where_field}: {text:?} is not HH:MM")))?;
    if h > 23 || m > 59 {
        return Err(AsusiusError::Validation(format!(
            "{where_field}: {text:?} is not HH:MM"
        )));
    }
    Ok(h * 60 + m)
}

pub fn format_hhmm(minutes: u32) -> String {
    format!("{:02}:{:02}", (minutes / 60) % 24, minutes % 60)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuleTrigger {
    Power {
        source: String,
    },
    Battery {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        below: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        above: Option<u8>,
        #[serde(default = "default_hysteresis")]
        hysteresis: u8,
    },
    App {
        names: Vec<String>,
    },
    Schedule {
        #[serde(default = "default_days")]
        days: Vec<String>,
        start: String,
        end: String,
    },
    Profile {
        value: String,
    },
}

fn default_hysteresis() -> u8 {
    3
}

fn default_days() -> Vec<String> {
    DAYS.iter().map(|s| (*s).to_string()).collect()
}

impl RuleTrigger {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Power { .. } => "power",
            Self::Battery { .. } => "battery",
            Self::App { .. } => "app",
            Self::Schedule { .. } => "schedule",
            Self::Profile { .. } => "profile",
        }
    }

    pub fn from_value(v: &Value, where_field: &str) -> Result<Self> {
        let obj = v.as_object().ok_or_else(|| {
            AsusiusError::Validation(format!("{where_field}: expected an object with 'type'"))
        })?;
        let t = obj
            .get("type")
            .and_then(|x| x.as_str())
            .ok_or_else(|| AsusiusError::Validation(format!("{where_field}: missing 'type'")))?;
        match t {
            "power" => {
                let src = obj
                    .get("source")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if src != "ac" && src != "battery" {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}: source must be 'ac' or 'battery'"
                    )));
                }
                Ok(Self::Power { source: src })
            }
            "battery" => {
                let below = obj.get("below").and_then(|x| x.as_u64());
                let above = obj.get("above").and_then(|x| x.as_u64());
                if below.is_some() == above.is_some() {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}: give exactly one of 'below' or 'above'"
                    )));
                }
                if let Some(b) = below {
                    if !(1..=99).contains(&b) {
                        return Err(AsusiusError::Validation(format!(
                            "{where_field}.below: {b} outside 1-99"
                        )));
                    }
                }
                if let Some(a) = above {
                    if !(1..=99).contains(&a) {
                        return Err(AsusiusError::Validation(format!(
                            "{where_field}.above: {a} outside 1-99"
                        )));
                    }
                }
                let hyst = obj.get("hysteresis").and_then(|x| x.as_u64()).unwrap_or(3);
                if hyst > 20 {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}.hysteresis: {hyst} outside 0-20"
                    )));
                }
                Ok(Self::Battery {
                    below: below.map(|v| v as u8),
                    above: above.map(|v| v as u8),
                    hysteresis: hyst as u8,
                })
            }
            "app" => {
                let arr = obj.get("names").and_then(|x| x.as_array()).ok_or_else(|| {
                    AsusiusError::Validation(format!(
                        "{where_field}: names must be a list of 1-32 names"
                    ))
                })?;
                if arr.is_empty() || arr.len() > 32 {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}: names must contain 1-32 entries"
                    )));
                }
                let mut clean = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item.as_str().map(str::trim).unwrap_or("");
                    if s.is_empty() || s.len() > 128 {
                        return Err(AsusiusError::Validation(format!(
                            "{where_field}: bad application name {item}"
                        )));
                    }
                    clean.push(s.to_string());
                }
                Ok(Self::App { names: clean })
            }
            "schedule" => {
                let raw_days = obj.get("days").and_then(|x| x.as_array());
                let days = match raw_days {
                    Some(arr) => {
                        if arr.is_empty() {
                            return Err(AsusiusError::Validation(format!(
                                "{where_field}: days must be non-empty"
                            )));
                        }
                        let mut dset = Vec::new();
                        for d in arr {
                            let ds = d.as_str().unwrap_or("");
                            if !DAYS.contains(&ds) {
                                return Err(AsusiusError::Validation(format!(
                                    "{where_field}: unknown day {ds:?}"
                                )));
                            }
                            if !dset.iter().any(|x| x == ds) {
                                dset.push(ds.to_string());
                            }
                        }
                        dset
                    }
                    None => default_days(),
                };
                let s_raw = obj.get("start").and_then(|x| x.as_str()).unwrap_or("");
                let e_raw = obj.get("end").and_then(|x| x.as_str()).unwrap_or("");
                let s_m = parse_hhmm(s_raw, &format!("{where_field}.start"))?;
                let e_m = parse_hhmm(e_raw, &format!("{where_field}.end"))?;
                if s_m == e_m {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}: start and end must differ"
                    )));
                }
                Ok(Self::Schedule {
                    days,
                    start: format_hhmm(s_m),
                    end: format_hhmm(e_m),
                })
            }
            "profile" => {
                let val_raw = obj.get("value").and_then(|x| x.as_str()).unwrap_or("");
                let p = Profile::parse(val_raw)?;
                Ok(Self::Profile {
                    value: p.as_str().to_string(),
                })
            }
            other => Err(AsusiusError::Validation(format!(
                "{where_field}: unknown trigger type {other:?}"
            ))),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Power { source } => {
                if source == "ac" {
                    "On AC power".into()
                } else {
                    "On battery".into()
                }
            }
            Self::Battery {
                below,
                above,
                hysteresis,
            } => {
                if let Some(b) = below {
                    format!("Battery below {b}% (±{hysteresis}%)")
                } else {
                    format!("Battery above {}% (±{hysteresis}%)", above.unwrap_or(80))
                }
            }
            Self::App { names } => {
                if names.len() <= 2 {
                    format!("App running: {}", names.join(", "))
                } else {
                    format!("App running: {} +{} more", names[0], names.len() - 1)
                }
            }
            Self::Schedule { days, start, end } => {
                let day_lbl = if days.len() == 7 {
                    "Daily".to_string()
                } else {
                    days.join(",")
                };
                format!("{day_lbl} {start}–{end}")
            }
            Self::Profile { value } => format!("When profile is {value}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleAction {
    #[serde(rename = "type")]
    pub action_type: String,
    #[serde(flatten)]
    pub params: Map<String, Value>,
}

impl RuleAction {
    pub fn conflict_key(&self) -> Option<&'static str> {
        match self.action_type.as_str() {
            "profile" => Some("profile"),
            "kbd_colour" | "kbd_effect" => Some("kbd"),
            "kbd_brightness" => Some("kbd_brightness"),
            "charge_limit" => Some("charge_limit"),
            "panel_overdrive" => Some("panel_overdrive"),
            "ppd" => Some("ppd"),
            "effect" => Some("effect"),
            "refresh_rate" => Some("refresh_rate"),
            _ => None,
        }
    }

    pub fn target_value(&self) -> Value {
        match self.action_type.as_str() {
            "kbd_colour" => {
                let rgb = self
                    .params
                    .get("colour")
                    .and_then(|v| v.as_str())
                    .and_then(parse_hex_rgb_bytes)
                    .unwrap_or([158, 42, 71]);
                serde_json::json!({
                    "mode": 0,
                    "colour1": [rgb[0], rgb[1], rgb[2]],
                    "colour2": [0, 0, 0],
                    "speed": 1,
                    "direction": 0
                })
            }
            "kbd_effect" => Value::Object(self.params.clone()),
            "effect" => {
                let mut m = self.params.clone();
                if m.get("stop").and_then(|v| v.as_bool()) == Some(true) {
                    m.insert("name".into(), Value::String("off".into()));
                }
                Value::Object(m)
            }
            "refresh_rate" => {
                let mut m = Map::new();
                if let Some(hz) = self
                    .params
                    .get("value")
                    .or_else(|| self.params.get("hz"))
                    .and_then(|v| v.as_f64())
                {
                    m.insert("hz".into(), Value::from(hz));
                }
                if let Some(conn) = self.params.get("connector").and_then(|v| v.as_str()) {
                    m.insert("connector".into(), Value::String(conn.to_string()));
                }
                Value::Object(m)
            }
            _ => self.params.get("value").cloned().unwrap_or(Value::Null),
        }
    }

    pub fn from_value(v: &Value, where_field: &str) -> Result<Self> {
        let obj = v.as_object().ok_or_else(|| {
            AsusiusError::Validation(format!("{where_field}: expected an action object"))
        })?;
        let t = obj
            .get("type")
            .and_then(|x| x.as_str())
            .ok_or_else(|| AsusiusError::Validation(format!("{where_field}: missing 'type'")))?;
        if !ACTION_TYPES.contains(&t) {
            return Err(AsusiusError::Validation(format!(
                "{where_field}: unknown action type {t:?}"
            )));
        }
        let mut params = obj.clone();
        params.remove("type");
        match t {
            "profile" => {
                let raw = params.get("value").and_then(|x| x.as_str()).unwrap_or("");
                let p = Profile::parse(raw)?;
                params.insert("value".into(), Value::String(p.as_str().into()));
            }
            "kbd_colour" => {
                let raw = params
                    .get("colour")
                    .or_else(|| params.get("color"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let norm = normalize_hex_rgb(raw).ok_or_else(|| {
                    AsusiusError::Validation(format!("{where_field}: invalid hex colour {raw:?}"))
                })?;
                params.insert("colour".into(), Value::String(norm));
                params.remove("color");
            }
            "kbd_brightness" => {
                let val = params
                    .get("value")
                    .and_then(|x| x.as_u64())
                    .ok_or_else(|| {
                        AsusiusError::Validation(format!(
                            "{where_field}: brightness value must be 0..=3"
                        ))
                    })?;
                if val > 3 {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}: brightness {val} outside 0..=3"
                    )));
                }
            }
            "charge_limit" => {
                let val = params
                    .get("value")
                    .and_then(|x| x.as_i64())
                    .ok_or_else(|| {
                        AsusiusError::Validation(format!(
                            "{where_field}: charge_limit must be integer 20..=100"
                        ))
                    })?;
                validate_charge_limit(val)?;
            }
            "panel_overdrive" => {
                if params.get("value").and_then(|x| x.as_bool()).is_none() {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}: panel_overdrive value must be boolean"
                    )));
                }
            }
            "ppd" => {
                let raw = params.get("value").and_then(|x| x.as_str()).unwrap_or("");
                if !PPD_NAMES.contains(&raw) {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}: ppd value must be one of {}",
                        PPD_NAMES.join(", ")
                    )));
                }
            }
            "effect" => {
                let name = params
                    .get("name")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if name.is_none() && params.get("stop").and_then(|x| x.as_bool()) != Some(true) {
                    params.insert("name".into(), Value::String("off".into()));
                }
            }
            "refresh_rate" => {
                let hz = params
                    .get("value")
                    .or_else(|| params.get("hz"))
                    .and_then(|x| x.as_f64())
                    .ok_or_else(|| {
                        AsusiusError::Validation(format!(
                            "{where_field}: refresh_rate value must be a number in 24..=500 Hz"
                        ))
                    })?;
                if !hz.is_finite() || !(24.0..=500.0).contains(&hz) {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}: refresh_rate {hz} outside 24..=500 Hz"
                    )));
                }
                params.insert("value".into(), Value::from(hz));
                if let Some(raw_conn) = params.get("connector").and_then(|x| x.as_str()) {
                    let conn = raw_conn.trim();
                    if conn.is_empty() || conn.len() > 64 {
                        return Err(AsusiusError::Validation(format!(
                            "{where_field}: invalid display connector {raw_conn:?}"
                        )));
                    }
                    params.insert("connector".into(), Value::String(conn.to_string()));
                }
            }
            _ => {}
        }
        Ok(Self {
            action_type: t.to_string(),
            params,
        })
    }

    pub fn describe(&self) -> String {
        match self.action_type.as_str() {
            "profile" => format!(
                "Profile: {}",
                self.params
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?")
            ),
            "kbd_colour" => format!(
                "Keyboard: {}",
                self.params
                    .get("colour")
                    .and_then(|v| v.as_str())
                    .unwrap_or("#9e2a47")
            ),
            "kbd_brightness" => format!(
                "Keyboard brightness: {}",
                self.params
                    .get("value")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
            ),
            "charge_limit" => format!(
                "Charge limit: {}%",
                self.params
                    .get("value")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(80)
            ),
            "panel_overdrive" => {
                let on = self
                    .params
                    .get("value")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                format!("Panel overdrive: {}", if on { "On" } else { "Off" })
            }
            "ppd" => format!(
                "Power mode: {}",
                self.params
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or("balanced")
            ),
            "effect" => {
                let name = self
                    .params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("off");
                if name == "off" {
                    "Keyboard effect: Off".into()
                } else {
                    format!("Keyboard effect: {name}")
                }
            }
            "kbd_effect" => "Keyboard hardware effect".into(),
            "refresh_rate" => {
                let hz = self
                    .params
                    .get("value")
                    .or_else(|| self.params.get("hz"))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(60.0);
                if (hz - hz.round()).abs() < 0.05 {
                    format!("Refresh rate: {:.0} Hz", hz)
                } else {
                    format!("Refresh rate: {:.2} Hz", hz)
                }
            }
            other => other.to_string(),
        }
    }
}

pub fn normalize_hex_rgb(raw: &str) -> Option<String> {
    let s = raw.trim().trim_start_matches('#');
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", s.to_ascii_lowercase()))
}

pub fn parse_hex_rgb_bytes(raw: &str) -> Option<[u8; 3]> {
    let norm = normalize_hex_rgb(raw)?;
    let hex = &norm[1..];
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationRule {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub trigger: RuleTrigger,
    pub actions: Vec<RuleAction>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_debounce")]
    pub debounce_s: u32,
    #[serde(default = "default_true")]
    pub restore: bool,
}

fn default_true() -> bool {
    true
}

fn default_debounce() -> u32 {
    2
}

impl AutomationRule {
    pub fn from_value(v: &Value, index: usize) -> Result<Self> {
        let where_field = format!("automation.rules[{index}]");
        let obj = v.as_object().ok_or_else(|| {
            AsusiusError::Validation(format!("{where_field}: expected rule object"))
        })?;
        let name = obj
            .get("name")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 80)
            .ok_or_else(|| {
                AsusiusError::Validation(format!("{where_field}: name must be 1..=80 chars"))
            })?
            .to_string();
        let id = obj
            .get("id")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| slugify_rule_id(&name));
        if id.len() > 48
            || !id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        {
            return Err(AsusiusError::Validation(format!(
                "{where_field}: invalid rule id {id:?}"
            )));
        }
        let enabled = obj.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
        let priority = obj
            .get("priority")
            .and_then(|x| x.as_i64())
            .unwrap_or(0)
            .clamp(-100, 100) as i32;
        let debounce_s = obj
            .get("debounce_s")
            .and_then(|x| x.as_u64())
            .unwrap_or(2)
            .min(600) as u32;
        let restore = obj.get("restore").and_then(|x| x.as_bool()).unwrap_or(true);

        let trig_val = obj
            .get("trigger")
            .ok_or_else(|| AsusiusError::Validation(format!("{where_field}: missing trigger")))?;
        let trigger = RuleTrigger::from_value(trig_val, &format!("{where_field}.trigger"))?;

        let raw_actions = obj
            .get("actions")
            .and_then(|x| x.as_array())
            .ok_or_else(|| {
                AsusiusError::Validation(format!("{where_field}: missing actions list"))
            })?;
        if raw_actions.is_empty() || raw_actions.len() > 8 {
            return Err(AsusiusError::Validation(format!(
                "{where_field}: actions must have 1-8 items"
            )));
        }
        let mut actions = Vec::with_capacity(raw_actions.len());
        let mut seen_keys = BTreeSet::new();
        for (a_idx, av) in raw_actions.iter().enumerate() {
            let act = RuleAction::from_value(av, &format!("{where_field}.actions[{a_idx}]"))?;
            if let Some(ck) = act.conflict_key() {
                if !seen_keys.insert(ck) {
                    return Err(AsusiusError::Validation(format!(
                        "{where_field}: duplicate action targeting {ck}"
                    )));
                }
            }
            actions.push(act);
        }

        Ok(Self {
            id,
            name,
            enabled,
            trigger,
            actions,
            priority,
            debounce_s,
            restore,
        })
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    pub fn summary(&self) -> String {
        let acts: Vec<String> = self.actions.iter().map(RuleAction::describe).collect();
        format!("{} -> {}", self.trigger.describe(), acts.join(", "))
    }
}

pub fn parse_rules_from_values(raw: &[Value]) -> Result<Vec<AutomationRule>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut ids = BTreeSet::new();
    for (idx, val) in raw.iter().enumerate() {
        let rule = AutomationRule::from_value(val, idx)?;
        if !ids.insert(rule.id.clone()) {
            return Err(AsusiusError::Validation(format!(
                "duplicate automation rule id {:?}",
                rule.id
            )));
        }
        out.push(rule);
    }
    Ok(out)
}

#[derive(Debug, Clone, Default)]
pub struct WorldState {
    pub now_unix_s: i64,
    pub local_minutes: u32,
    pub weekday: usize,
    pub on_ac: Option<bool>,
    pub battery: Option<u8>,
    pub apps: BTreeSet<String>,
    pub desktop_ids: BTreeSet<String>,
    pub profile: Option<String>,
}

fn norm_app(name: &str) -> String {
    let low = name.trim().to_ascii_lowercase();
    low.strip_suffix(".desktop").unwrap_or(&low).to_string()
}

pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn match_in_set(
    names: &[String],
    set: &BTreeSet<String>,
    allow_tail_and_comm: bool,
) -> Option<String> {
    for raw in names {
        let key = norm_app(raw);
        if key.is_empty() {
            continue;
        }
        if set.contains(&key) {
            return Some(key);
        }
        if allow_tail_and_comm {
            if let Some((_, tail)) = key.rsplit_once('.') {
                if set.contains(tail) {
                    return Some(tail.to_string());
                }
            }
            if key.len() > 15 {
                let short = truncate_utf8_bytes(&key, 15);
                if !short.is_empty() && set.contains(short) {
                    return Some(short.to_string());
                }
            }
        }
    }
    None
}

/// Returns `(matched_name, is_resolved_desktop_id)` for an app rule trigger.
pub fn matched_app(names: &[String], st: &WorldState) -> Option<(String, bool)> {
    if let Some(id) = match_in_set(names, &st.desktop_ids, false) {
        return Some((id, true));
    }
    match_in_set(names, &st.apps, true).map(|p| (p, false))
}

pub fn app_matches(names: &[String], apps: &BTreeSet<String>) -> bool {
    match_in_set(names, apps, true).is_some()
}

pub fn in_schedule(
    days: &[String],
    start: &str,
    end: &str,
    weekday: usize,
    local_minutes: u32,
) -> bool {
    let Ok(s_min) = parse_hhmm(start, "start") else {
        return false;
    };
    let Ok(e_min) = parse_hhmm(end, "end") else {
        return false;
    };
    let today = DAYS[weekday % 7];
    let yesterday = DAYS[(weekday + 6) % 7];
    let has_day = |d: &str| days.iter().any(|x| x.eq_ignore_ascii_case(d));
    if s_min < e_min {
        has_day(today) && local_minutes >= s_min && local_minutes < e_min
    } else {
        (has_day(today) && local_minutes >= s_min) || (has_day(yesterday) && local_minutes < e_min)
    }
}

pub fn trigger_active(trig: &RuleTrigger, st: &WorldState, prev: bool) -> Option<bool> {
    match trig {
        RuleTrigger::Power { source } => st.on_ac.map(|ac| if source == "ac" { ac } else { !ac }),
        RuleTrigger::Battery {
            below,
            above,
            hysteresis,
        } => {
            let bat = st.battery?;
            if let Some(b) = below {
                Some(bat <= *b || (prev && bat < b.saturating_add(*hysteresis)))
            } else if let Some(a) = above {
                Some(bat >= *a || (prev && bat > a.saturating_sub(*hysteresis)))
            } else {
                Some(false)
            }
        }
        RuleTrigger::App { names } => Some(matched_app(names, st).is_some()),
        RuleTrigger::Schedule { days, start, end } => {
            Some(in_schedule(days, start, end, st.weekday, st.local_minutes))
        }
        RuleTrigger::Profile { value } => {
            st.profile.as_deref().map(|p| p.eq_ignore_ascii_case(value))
        }
    }
}

pub fn compute_rule_winners(
    active_rules: &[(usize, &AutomationRule)],
) -> BTreeMap<String, (AutomationRule, Value, Vec<String>)> {
    let mut sorted = active_rules.to_vec();
    sorted.sort_by(|(ia, a), (ib, b)| b.priority.cmp(&a.priority).then(ia.cmp(ib)));
    let mut win: BTreeMap<String, (AutomationRule, Value, Vec<String>)> = BTreeMap::new();
    for (_, r) in sorted {
        for a in &r.actions {
            let Some(key) = a.conflict_key() else {
                continue;
            };
            if let Some(existing) = win.get_mut(key) {
                existing.2.push(r.id.clone());
            } else {
                win.insert(key.to_string(), (r.clone(), a.target_value(), Vec::new()));
            }
        }
    }
    win
}

pub fn evaluate_rules_preview(rules: &[AutomationRule], st: &WorldState) -> Value {
    let mut matched = Vec::new();
    let mut active_rules: Vec<(usize, &AutomationRule)> = Vec::new();
    for (idx, r) in rules.iter().enumerate() {
        if r.enabled && trigger_active(&r.trigger, st, false) == Some(true) {
            matched.push(r.id.clone());
            active_rules.push((idx, r));
        }
    }
    let win = compute_rule_winners(&active_rules);
    let mut winners = Map::new();
    let mut actions = Vec::new();
    for (k, (rule, val, overrides)) in win {
        actions.push(json!({
            "key": k,
            "rule": rule.id,
            "name": rule.name,
            "value": val,
            "overrides": overrides,
        }));
        winners.insert(
            k,
            json!({
                "rule": rule.id,
                "name": rule.name,
                "value": val,
                "overrides": overrides,
            }),
        );
    }
    json!({
        "matched": matched,
        "winners": winners,
        "actions": actions,
    })
}
