// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Daemon automation engine: debounce, battery hysteresis, priority/order conflict
//! resolution, baseline capture + restore, and dry-run evaluation matching `f532e93:automation/engine.py`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use asusius_core::automation::{parse_hhmm, AutomationRule, RuleTrigger, DAYS, PPD_NAMES};
use asusius_core::config::prepare_private_dir;
use asusius_core::models::{KbdEffect, Profile};
use asusius_core::{AsusiusError, Result};
use asusius_sys::dbus::DbusTransport;
use asusius_sys::sysfs::SysfsBackend;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const RESTORE_CONFIG_MARKER: &str = "__config__";
const MAX_DAEMON_LOG_BYTES: u64 = 512 * 1024;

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

#[derive(Debug, Clone, Default)]
struct RuleRuntime {
    pending: bool,
    pending_since: f64,
    active: bool,
    seen: bool,
}

#[derive(Debug, Clone)]
struct Hold {
    rule_id: String,
    value: Value,
    restore: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationLogEntry {
    pub time: String,
    pub kind: String,
    pub rule: String,
    pub detail: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StepResult {
    pub active: Vec<String>,
    pub log: Vec<AutomationLogEntry>,
    pub holders: BTreeMap<String, String>,
}

pub type SinkFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait AutomationSink: Send + Sync {
    fn read<'a>(&'a self, key: &'a str) -> SinkFuture<'a, Result<Value>>;
    fn apply<'a>(
        &'a self,
        key: &'a str,
        value: &'a Value,
        dry_run: bool,
    ) -> SinkFuture<'a, Result<String>>;
}

pub struct LiveAutomationSink<'a> {
    pub sysfs: &'a SysfsBackend,
    pub dbus: &'a dyn DbusTransport,
    pub effect_override: &'a Mutex<Option<String>>,
    pub saved_kbd_under_fx: Option<KbdEffect>,
    pub updated_kbd: Arc<Mutex<Option<KbdEffect>>>,
    pub wake_notify: Option<&'a tokio::sync::Notify>,
}

fn parse_kbd_value(v: &Value) -> Result<KbdEffect> {
    let mode = v.get("mode").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let zone = v.get("zone").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let rgb = |k: &str, fb: [u8; 3]| -> [u8; 3] {
        let Some(arr) = v.get(k).and_then(|x| x.as_array()) else {
            return fb;
        };
        if arr.len() != 3 {
            return fb;
        }
        [
            arr[0].as_u64().unwrap_or(fb[0] as u64).min(255) as u8,
            arr[1].as_u64().unwrap_or(fb[1] as u64).min(255) as u8,
            arr[2].as_u64().unwrap_or(fb[2] as u64).min(255) as u8,
        ]
    };
    let speed = v.get("speed").and_then(|x| x.as_u64()).unwrap_or(1) as u32;
    let direction = v.get("direction").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let eff = KbdEffect {
        mode,
        zone,
        colour1: rgb("colour1", [0, 0, 0]),
        colour2: rgb("colour2", [0, 0, 0]),
        speed,
        direction,
    };
    eff.validate()?;
    Ok(eff)
}

impl<'a> LiveAutomationSink<'a> {
    fn read_fake_ppd(&self) -> Option<String> {
        if !self.sysfs.is_fake() {
            return None;
        }
        let p = self.sysfs.root().join("fake").join("ppd.json");
        let raw = fs::read_to_string(p).ok()?;
        let v: Value = serde_json::from_str(&raw).ok()?;
        v.get("profile")
            .and_then(|x| x.as_str())
            .map(ToString::to_string)
    }

    fn write_fake_ppd(&self, profile: &str) -> Result<String> {
        let dir = self.sysfs.root().join("fake");
        fs::create_dir_all(&dir)?;
        let p = dir.join("ppd.json");
        let body = serde_json::to_string(&json!({"profile": profile}))
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
        fs::write(&p, body)?;
        Ok(format!("set power-profiles-daemon to {profile} (fake)"))
    }
}

impl<'a> AutomationSink for LiveAutomationSink<'a> {
    fn read<'b>(&'b self, key: &'b str) -> SinkFuture<'b, Result<Value>> {
        Box::pin(async move {
            match key {
                "profile" => {
                    let prof = if let Ok((p, _)) = self.dbus.get_profile().await {
                        p
                    } else {
                        self.sysfs.get_profile()?
                    };
                    Ok(Value::String(prof.as_str().to_string()))
                }
                "kbd" => {
                    if let Some(ref saved) = self.saved_kbd_under_fx {
                        return serde_json::to_value(saved)
                            .map_err(|e| AsusiusError::Backend(e.to_string()));
                    }
                    let rgb = self.dbus.get_kbd_rgb().await?;
                    serde_json::to_value(&rgb.mode_data)
                        .map_err(|e| AsusiusError::Backend(e.to_string()))
                }
                "kbd_brightness" => {
                    let lvl = if let Ok((cur, _)) = self.dbus.get_kbd_brightness().await {
                        cur
                    } else {
                        self.sysfs.get_kbd_brightness()?.0
                    };
                    Ok(json!(lvl))
                }
                "charge_limit" => {
                    let lim = if let Ok(v) = self.dbus.get_battery_threshold().await {
                        v
                    } else {
                        self.sysfs.get_battery_threshold()?
                    };
                    Ok(json!(lim))
                }
                "panel_overdrive" => {
                    if let Ok(v) = self.dbus.get_platform_attr("panel_overdrive").await {
                        return Ok(json!(v != 0));
                    }
                    let attrs = self.sysfs.get_attributes()?;
                    let found = attrs
                        .into_iter()
                        .find(|a| a.name == "panel_overdrive")
                        .and_then(|a| a.current)
                        .ok_or_else(|| {
                            AsusiusError::BackendUnavailable(
                                "panel_overdrive attribute not present".into(),
                            )
                        })?;
                    Ok(json!(found != 0))
                }
                "ppd" => {
                    if let Some(p) = self.read_fake_ppd() {
                        return Ok(Value::String(p));
                    }
                    Ok(Value::String(self.dbus.get_ppd_profile().await?))
                }
                "effect" => {
                    let ov = self.effect_override.lock().ok().and_then(|g| g.clone());
                    Ok(match ov {
                        Some(name) => json!({ "name": name }),
                        None => Value::String(RESTORE_CONFIG_MARKER.into()),
                    })
                }
                _ => Err(AsusiusError::Validation(format!("unknown setting {key:?}"))),
            }
        })
    }

    fn apply<'b>(
        &'b self,
        key: &'b str,
        value: &'b Value,
        dry_run: bool,
    ) -> SinkFuture<'b, Result<String>> {
        Box::pin(async move {
            match key {
                "profile" => {
                    let raw = value.as_str().unwrap_or("");
                    let prof = Profile::parse(raw)?;
                    if dry_run {
                        return Ok(format!("dry run: would set profile to {}", prof.as_str()));
                    }
                    if self.dbus.set_profile(prof).await.is_ok() {
                        return Ok(format!("profile -> {} via asusd", prof.as_str()));
                    }
                    self.sysfs.set_profile(prof)?;
                    Ok(format!("profile -> {} via sysfs", prof.as_str()))
                }
                "kbd" => {
                    let eff = parse_kbd_value(value)?;
                    if dry_run {
                        return Ok(format!("dry run: would set keyboard mode {}", eff.mode));
                    }
                    self.dbus.set_kbd_effect(&eff).await?;
                    let eff_mode = eff.mode;
                    if let Ok(mut g) = self.updated_kbd.lock() {
                        *g = Some(eff);
                    }
                    Ok(format!("keyboard mode -> {eff_mode}"))
                }
                "kbd_brightness" => {
                    let lvl = value.as_u64().ok_or_else(|| {
                        AsusiusError::Validation("kbd_brightness must be 0..=3".into())
                    })? as u32;
                    if lvl > 3 {
                        return Err(AsusiusError::Validation(format!(
                            "kbd_brightness {lvl} outside 0..=3"
                        )));
                    }
                    if dry_run {
                        return Ok(format!("dry run: would set keyboard brightness to {lvl}"));
                    }
                    if self.dbus.set_kbd_brightness(lvl).await.is_ok() {
                        return Ok(format!("keyboard brightness -> {lvl} via dbus"));
                    }
                    self.sysfs.set_kbd_brightness(lvl)?;
                    Ok(format!("keyboard brightness -> {lvl} via sysfs"))
                }
                "charge_limit" => {
                    let pct = value.as_i64().ok_or_else(|| {
                        AsusiusError::Validation("charge_limit must be integer".into())
                    })?;
                    asusius_core::models::validate_charge_limit(pct)?;
                    if dry_run {
                        return Ok(format!("dry run: would set charge limit to {pct}%"));
                    }
                    if self.dbus.set_battery_threshold(pct).await.is_ok() {
                        return Ok(format!("charge limit -> {pct}% via dbus"));
                    }
                    self.sysfs.set_battery_threshold(pct)?;
                    Ok(format!("charge limit -> {pct}% via sysfs"))
                }
                "panel_overdrive" => {
                    let on = value.as_bool().ok_or_else(|| {
                        AsusiusError::Validation("panel_overdrive must be boolean".into())
                    })?;
                    let want = if on { 1 } else { 0 };
                    if dry_run {
                        return Ok(format!("dry run: would set panel_overdrive to {want}"));
                    }
                    if self
                        .dbus
                        .set_platform_attr("panel_overdrive", want)
                        .await
                        .is_ok()
                    {
                        return Ok(format!("panel_overdrive -> {want} via dbus"));
                    }
                    self.sysfs.set_attribute("panel_overdrive", want)?;
                    Ok(format!("panel_overdrive -> {want} via sysfs"))
                }
                "ppd" => {
                    let name = value.as_str().unwrap_or("");
                    if !PPD_NAMES.contains(&name) {
                        return Err(AsusiusError::Validation(format!(
                            "ppd must be one of {}",
                            PPD_NAMES.join(", ")
                        )));
                    }
                    if dry_run {
                        return Ok(format!("dry run: would set PPD to {name}"));
                    }
                    if self.sysfs.is_fake() {
                        return self.write_fake_ppd(name);
                    }
                    self.dbus.set_ppd_profile(name).await?;
                    Ok(format!("set power-profiles-daemon to {name}"))
                }
                "effect" => {
                    let want_name = if value.as_str() == Some(RESTORE_CONFIG_MARKER) {
                        None
                    } else {
                        Some(
                            value
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or("off")
                                .to_string(),
                        )
                    };
                    if dry_run {
                        return Ok(match want_name {
                            Some(ref n) => format!("dry run: would override effect to {n}"),
                            None => "dry run: would restore config effect".into(),
                        });
                    }
                    if let Ok(mut g) = self.effect_override.lock() {
                        *g = want_name.clone();
                    }
                    if let Some(notify) = self.wake_notify {
                        notify.notify_one();
                    }
                    Ok(match want_name {
                        Some(n) => format!("keyboard effect -> {n}"),
                        None => "keyboard effect -> restored config".into(),
                    })
                }
                _ => Err(AsusiusError::Validation(format!("unknown setting {key:?}"))),
            }
        })
    }
}

pub struct AutomationEngine {
    pub dry_run: bool,
    pub sync_ppd: bool,
    rules: Vec<AutomationRule>,
    rt: BTreeMap<String, RuleRuntime>,
    holds: BTreeMap<String, Hold>,
    dry_holds: BTreeMap<String, Hold>,
    baseline: BTreeMap<String, Value>,
    log: VecDeque<AutomationLogEntry>,
    max_log: usize,
}

impl Default for AutomationEngine {
    fn default() -> Self {
        Self::new(false, false)
    }
}

impl AutomationEngine {
    pub fn new(dry_run: bool, sync_ppd: bool) -> Self {
        Self {
            dry_run,
            sync_ppd,
            rules: Vec::new(),
            rt: BTreeMap::new(),
            holds: BTreeMap::new(),
            dry_holds: BTreeMap::new(),
            baseline: BTreeMap::new(),
            log: VecDeque::with_capacity(200),
            max_log: 200,
        }
    }

    pub fn set_dry_run(&mut self, dry_run: bool) {
        if self.dry_run != dry_run {
            self.dry_holds.clear();
            // Reset pending/active rule state when entering live mode so a simulated match
            // never suppresses the first real live evaluation or application.
            if !dry_run {
                self.rt.clear();
            }
            self.dry_run = dry_run;
        }
    }

    pub fn set_rules(&mut self, rules: Vec<AutomationRule>) {
        let ids: BTreeSet<String> = rules.iter().map(|r| r.id.clone()).collect();
        self.rules = rules;
        self.rt.retain(|k, _| ids.contains(k));
    }

    pub fn rules(&self) -> &[AutomationRule] {
        &self.rules
    }

    pub fn active_ids(&self) -> Vec<String> {
        self.rules
            .iter()
            .filter(|r| self.rt.get(&r.id).is_some_and(|rt| rt.active))
            .map(|r| r.id.clone())
            .collect()
    }

    pub fn holders(&self) -> BTreeMap<String, String> {
        self.holds
            .iter()
            .map(|(k, h)| (k.clone(), h.rule_id.clone()))
            .collect()
    }

    pub fn recent_log(&self) -> Vec<AutomationLogEntry> {
        self.log.iter().cloned().collect()
    }

    fn record_entry(
        &mut self,
        unix_s: i64,
        kind: &str,
        rule: &str,
        detail: String,
        key: &str,
    ) -> AutomationLogEntry {
        let entry = AutomationLogEntry {
            time: format!("{unix_s}"),
            kind: kind.to_string(),
            rule: rule.to_string(),
            detail,
            key: key.to_string(),
            dry_run: self.dry_run,
        };
        if self.log.len() >= self.max_log {
            self.log.pop_front();
        }
        self.log.push_back(entry.clone());
        entry
    }

    pub async fn step(
        &mut self,
        st: &WorldState,
        now_mono_s: f64,
        sink: &dyn AutomationSink,
    ) -> StepResult {
        let mut out = StepResult::default();
        let rules = self.rules.clone();
        for rule in &rules {
            let rt = self
                .rt
                .entry(rule.id.clone())
                .or_insert_with(|| RuleRuntime {
                    pending: false,
                    pending_since: now_mono_s,
                    active: false,
                    seen: false,
                });
            if !rule.enabled {
                if rt.active {
                    rt.active = false;
                    rt.pending = false;
                    out.log.push(self.record_entry(
                        st.now_unix_s,
                        "deactivate",
                        &rule.id,
                        "rule disabled".into(),
                        "",
                    ));
                }
                continue;
            }
            let Some(raw) = trigger_active(&rule.trigger, st, rt.pending) else {
                continue;
            };
            if raw != rt.pending || !rt.seen {
                if raw != rt.pending {
                    rt.pending_since = now_mono_s;
                }
                rt.pending = raw;
                rt.seen = true;
            }
            if rt.pending != rt.active && (now_mono_s - rt.pending_since) >= rule.debounce_s as f64
            {
                rt.active = rt.pending;
                let kind = if rt.active { "activate" } else { "deactivate" };
                let detail = match (&rule.trigger, rt.active) {
                    (RuleTrigger::App { names }, true) => match matched_app(names, st) {
                        Some((m, true)) => {
                            format!("{} (matched desktop app {m})", rule.trigger.describe())
                        }
                        Some((m, false)) => {
                            format!("{} (matched process {m})", rule.trigger.describe())
                        }
                        None => rule.trigger.describe(),
                    },
                    _ => rule.trigger.describe(),
                };
                out.log
                    .push(self.record_entry(st.now_unix_s, kind, &rule.id, detail, ""));
            }
        }
        self.resolve(st.now_unix_s, sink, &mut out).await;
        out.active = self.active_ids();
        out.holders = self.holders();
        out
    }

    pub fn compute_winners(&self) -> BTreeMap<String, (AutomationRule, Value, Vec<String>)> {
        let mut active_rules: Vec<(usize, &AutomationRule)> = self
            .rules
            .iter()
            .enumerate()
            .filter(|(_, r)| r.enabled && self.rt.get(&r.id).is_some_and(|rt| rt.active))
            .collect();
        active_rules.sort_by(|(ia, a), (ib, b)| b.priority.cmp(&a.priority).then(ia.cmp(ib)));
        let mut win: BTreeMap<String, (AutomationRule, Value, Vec<String>)> = BTreeMap::new();
        for (_, r) in active_rules {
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

    async fn resolve(&mut self, now_unix_s: i64, sink: &dyn AutomationSink, out: &mut StepResult) {
        let win = self.compute_winners();
        if self.dry_run {
            let all_keys: BTreeSet<String> = win
                .keys()
                .cloned()
                .chain(self.dry_holds.keys().cloned())
                .collect();
            for key in all_keys {
                if let Some((rule, value, losers)) = win.get(&key) {
                    if let Some(hold) = self.dry_holds.get_mut(&key) {
                        if hold.rule_id == rule.id && &hold.value == value {
                            hold.restore = rule.restore;
                            continue;
                        }
                    }
                    if !losers.is_empty() {
                        out.log.push(self.record_entry(
                            now_unix_s,
                            "conflict",
                            &rule.id,
                            format!(
                                "{key}: wins over {} (priority {})",
                                losers.join(", "),
                                rule.priority
                            ),
                            &key,
                        ));
                    }
                    if self
                        .apply_one(now_unix_s, sink, out, "apply", &rule.id, &key, value)
                        .await
                    {
                        self.dry_holds.insert(
                            key.clone(),
                            Hold {
                                rule_id: rule.id.clone(),
                                value: value.clone(),
                                restore: rule.restore,
                            },
                        );
                    }
                } else if let Some(hold) = self.dry_holds.remove(&key) {
                    if hold.restore {
                        let base_opt = match self.baseline.get(&key).cloned() {
                            Some(b) => Some(b),
                            None => sink.read(&key).await.ok(),
                        };
                        if let Some(base_val) = base_opt {
                            self.apply_one(
                                now_unix_s,
                                sink,
                                out,
                                "restore",
                                &hold.rule_id,
                                &key,
                                &base_val,
                            )
                            .await;
                        }
                    }
                }
            }
            return;
        }

        let all_keys: BTreeSet<String> = win
            .keys()
            .cloned()
            .chain(self.holds.keys().cloned())
            .collect();

        for key in all_keys {
            if let Some((rule, value, losers)) = win.get(&key) {
                if let Some(hold) = self.holds.get_mut(&key) {
                    if hold.rule_id == rule.id && &hold.value == value {
                        hold.restore = rule.restore;
                        continue;
                    }
                }
                if !losers.is_empty() {
                    out.log.push(self.record_entry(
                        now_unix_s,
                        "conflict",
                        &rule.id,
                        format!(
                            "{key}: wins over {} (priority {})",
                            losers.join(", "),
                            rule.priority
                        ),
                        &key,
                    ));
                }
                let had_baseline = self.baseline.contains_key(&key);
                if !had_baseline {
                    if let Ok(base) = sink.read(&key).await {
                        self.baseline.insert(key.clone(), base);
                    }
                }
                if self
                    .apply_one(now_unix_s, sink, out, "apply", &rule.id, &key, value)
                    .await
                {
                    self.holds.insert(
                        key.clone(),
                        Hold {
                            rule_id: rule.id.clone(),
                            value: value.clone(),
                            restore: rule.restore,
                        },
                    );
                } else if !had_baseline && !self.holds.contains_key(&key) {
                    self.baseline.remove(&key);
                }
            } else if let Some(hold) = self.holds.remove(&key) {
                if hold.restore {
                    if let Some(base_val) = self.baseline.get(&key).cloned() {
                        let ok = self
                            .apply_one(
                                now_unix_s,
                                sink,
                                out,
                                "restore",
                                &hold.rule_id,
                                &key,
                                &base_val,
                            )
                            .await;
                        if ok {
                            self.baseline.remove(&key);
                        } else {
                            // Keep held + baseline intact so a later tick retries restoration.
                            self.holds.insert(key, hold);
                        }
                    } else {
                        self.baseline.remove(&key);
                    }
                } else {
                    self.baseline.remove(&key);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_one(
        &mut self,
        now_unix_s: i64,
        sink: &dyn AutomationSink,
        out: &mut StepResult,
        kind: &str,
        rule_id: &str,
        key: &str,
        value: &Value,
    ) -> bool {
        match sink.apply(key, value, self.dry_run).await {
            Ok(detail) => {
                out.log
                    .push(self.record_entry(now_unix_s, kind, rule_id, detail, key));
            }
            Err(e) => {
                out.log.push(self.record_entry(
                    now_unix_s,
                    "error",
                    rule_id,
                    format!("{key}: {e}"),
                    key,
                ));
                return false;
            }
        }
        if key == "profile" && self.sync_ppd {
            if let Some(raw) = value.as_str() {
                if let Ok(prof) = Profile::parse(raw) {
                    let ppd = Value::String(prof.ppd_name().to_string());
                    match sink.apply("ppd", &ppd, self.dry_run).await {
                        Ok(detail) => {
                            out.log
                                .push(self.record_entry(now_unix_s, kind, rule_id, detail, "ppd"));
                        }
                        Err(e) => {
                            out.log.push(self.record_entry(
                                now_unix_s,
                                "error",
                                rule_id,
                                format!("ppd: {e}"),
                                "ppd",
                            ));
                        }
                    }
                }
            }
        }
        true
    }

    /// Reconcile active holds when automation is disabled, honoring each hold's `restore` flag
    /// and keeping any failed restorations retryable.
    pub async fn reconcile_disabled(
        &mut self,
        unix_s: i64,
        sink: &dyn AutomationSink,
    ) -> StepResult {
        let mut out = StepResult::default();
        self.dry_holds.clear();
        for rt in self.rt.values_mut() {
            rt.active = false;
            rt.pending = false;
        }
        let prev_dry = self.dry_run;
        self.dry_run = false;
        self.resolve(unix_s, sink, &mut out).await;
        self.dry_run = prev_dry;
        out.active = self.active_ids();
        out.holders = self.holders();
        out
    }

    pub async fn shutdown(
        &mut self,
        unix_s: i64,
        sink: &dyn AutomationSink,
    ) -> Vec<AutomationLogEntry> {
        self.reconcile_disabled(unix_s, sink).await.log
    }
}

pub fn evaluate_rules(rules: &[AutomationRule], st: &WorldState) -> Value {
    let mut eng = AutomationEngine::new(true, false);
    eng.set_rules(rules.to_vec());
    let mut matched = Vec::new();
    for r in rules {
        if r.enabled && trigger_active(&r.trigger, st, false) == Some(true) {
            eng.rt.insert(
                r.id.clone(),
                RuleRuntime {
                    pending: true,
                    pending_since: 0.0,
                    active: true,
                    seen: true,
                },
            );
            matched.push(r.id.clone());
        }
    }
    let win = eng.compute_winners();
    let mut winners = serde_json::Map::new();
    for (k, (rule, val, overrides)) in win {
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
    })
}

pub async fn dry_run_rule(rule: &AutomationRule, sink: &dyn AutomationSink) -> Vec<Value> {
    let mut out = Vec::with_capacity(rule.actions.len());
    for a in &rule.actions {
        let Some(key) = a.conflict_key() else {
            out.push(json!({
                "action": a.describe(),
                "ok": false,
                "detail": "unsupported action key",
            }));
            continue;
        };
        let val = a.target_value();
        match sink.apply(key, &val, true).await {
            Ok(detail) => out.push(json!({
                "action": a.describe(),
                "ok": true,
                "detail": detail,
            })),
            Err(e) => out.push(json!({
                "action": a.describe(),
                "ok": false,
                "detail": e.to_string(),
            })),
        }
    }
    out
}

pub fn append_automation_log(state_dir: &Path, entries: &[AutomationLogEntry]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    prepare_private_dir(state_dir)?;
    let path = state_dir.join("daemon.log");
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > MAX_DAEMON_LOG_BYTES {
            if let Ok(raw) = fs::read_to_string(&path) {
                let mut lines: Vec<&str> = raw.lines().collect();
                if lines.len() > 200 {
                    let drop_n = lines.len() - 200;
                    lines.drain(..drop_n);
                }
                let mut body = lines.join("\n");
                if !body.is_empty() {
                    body.push('\n');
                }
                let _ = fs::write(&path, body);
            }
        }
    }
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)?;
    for e in entries {
        if let Ok(line) = serde_json::to_string(e) {
            writeln!(f, "{line}")?;
        }
    }
    Ok(())
}
