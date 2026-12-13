// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{AsusiusError, Result};
use crate::models::{validate_charge_limit, Profile};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerScenario {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub profile: Profile,
    #[serde(default)]
    pub cpu_epp: Option<String>,
    #[serde(default)]
    pub turbo_boost: Option<bool>,
    #[serde(default)]
    pub ppt_limits: BTreeMap<String, i64>,
    #[serde(default)]
    pub fan_curve_preset: Option<String>,
    #[serde(default)]
    pub kbd_brightness: Option<u32>,
    #[serde(default)]
    pub charge_limit: Option<i64>,
    #[serde(default)]
    pub builtin: bool,
}

impl PowerScenario {
    pub fn validate(&self) -> Result<&Self> {
        if self.id.trim().is_empty()
            || self.id.len() > 48
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        {
            return Err(AsusiusError::Validation(format!(
                "invalid scenario id {:?}",
                self.id
            )));
        }
        if self.name.trim().is_empty() || self.name.len() > 64 {
            return Err(AsusiusError::Validation(
                "scenario name must be 1..=64 characters".into(),
            ));
        }
        if let Some(epp) = &self.cpu_epp {
            if !matches!(
                epp.as_str(),
                "default" | "performance" | "balance_performance" | "balance_power" | "power"
            ) {
                return Err(AsusiusError::Validation(format!("unknown cpu_epp {epp:?}")));
            }
        }
        if let Some(limit) = self.charge_limit {
            validate_charge_limit(limit)?;
        }
        if let Some(bri) = self.kbd_brightness {
            if bri > 255 {
                return Err(AsusiusError::Validation(
                    "kbd_brightness must be <= 255".into(),
                ));
            }
        }
        for (name, &val) in &self.ppt_limits {
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                return Err(AsusiusError::Validation(format!(
                    "invalid ppt limit name {name:?}"
                )));
            }
            if !(0..=500).contains(&val) {
                return Err(AsusiusError::Validation(format!(
                    "ppt limit {name} value {val} outside 0..=500"
                )));
            }
        }
        Ok(self)
    }
}

pub fn builtin_scenarios() -> Vec<PowerScenario> {
    vec![
        PowerScenario {
            id: "quiet-study".into(),
            name: "Quiet Study".into(),
            description: "Minimum acoustics and maximum battery runtime for light work.".into(),
            profile: Profile::Quiet,
            cpu_epp: Some("power".into()),
            turbo_boost: Some(false),
            ppt_limits: BTreeMap::new(),
            fan_curve_preset: Some("quiet".into()),
            kbd_brightness: Some(1),
            charge_limit: Some(80),
            builtin: true,
        },
        PowerScenario {
            id: "balanced".into(),
            name: "Everyday".into(),
            description: "Balanced performance for everyday use.".into(),
            profile: Profile::Balanced,
            cpu_epp: Some("balance_performance".into()),
            turbo_boost: Some(true),
            ppt_limits: BTreeMap::new(),
            fan_curve_preset: Some("balanced".into()),
            kbd_brightness: None,
            charge_limit: None,
            builtin: true,
        },
        PowerScenario {
            id: "docked-max".into(),
            name: "Docked Max".into(),
            description: "Full sustained CPU/GPU thermal headroom for gaming or heavy compiles."
                .into(),
            profile: Profile::Performance,
            cpu_epp: Some("performance".into()),
            turbo_boost: Some(true),
            ppt_limits: BTreeMap::new(),
            fan_curve_preset: Some("performance".into()),
            kbd_brightness: Some(3),
            charge_limit: None,
            builtin: true,
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameModeConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_game_scenario")]
    pub scenario_id: String,
    #[serde(default = "default_debounce")]
    pub enter_debounce_s: u64,
    #[serde(default = "default_debounce")]
    pub exit_debounce_s: u64,
    #[serde(default)]
    pub require_ac: bool,
    #[serde(default)]
    pub custom_process_names: Vec<String>,
    #[serde(default)]
    pub per_game_scenarios: BTreeMap<String, String>,
}

fn default_game_scenario() -> String {
    "docked-max".to_string()
}

fn default_debounce() -> u64 {
    4
}

impl Default for GameModeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            scenario_id: default_game_scenario(),
            enter_debounce_s: default_debounce(),
            exit_debounce_s: default_debounce(),
            require_ac: false,
            custom_process_names: Vec::new(),
            per_game_scenarios: BTreeMap::new(),
        }
    }
}

impl GameModeConfig {
    pub fn validate(&self) -> Result<&Self> {
        if self.enter_debounce_s > 120 || self.exit_debounce_s > 120 {
            return Err(AsusiusError::Validation(
                "game_mode debounce must be <= 120s".into(),
            ));
        }
        if self.custom_process_names.len() > 64 {
            return Err(AsusiusError::Validation(
                "game_mode.custom_process_names capped at 64 entries".into(),
            ));
        }
        for p in &self.custom_process_names {
            if p.trim().is_empty() || p.len() > 128 {
                return Err(AsusiusError::Validation(format!(
                    "invalid game_mode process name {p:?}"
                )));
            }
        }
        if self.per_game_scenarios.len() > 64 {
            return Err(AsusiusError::Validation(
                "game_mode.per_game_scenarios capped at 64 entries".into(),
            ));
        }
        for (pat, sid) in &self.per_game_scenarios {
            let p = pat.trim();
            let s = sid.trim();
            if p.is_empty() || p.len() > 128 || p.chars().any(char::is_control) {
                return Err(AsusiusError::Validation(format!(
                    "invalid game_mode per-game pattern {pat:?}"
                )));
            }
            if s.is_empty() || s.len() > 64 || s.chars().any(char::is_control) {
                return Err(AsusiusError::Validation(format!(
                    "invalid game_mode per-game preset id {sid:?}"
                )));
            }
        }
        Ok(self)
    }

    /// Resolve which preset ID applies to a detected game process.
    /// Explicit longest matching `per_game_scenarios` entry wins; otherwise falls back to `scenario_id`.
    pub fn scenario_for_process(&self, proc_name: &str, cmdline: &str) -> &str {
        let name_l = proc_name.trim().to_ascii_lowercase();
        let cmd_l = cmdline.to_ascii_lowercase();
        let mut best: Option<(usize, &str)> = None;
        for (pat, sid) in &self.per_game_scenarios {
            let p = pat.trim().to_ascii_lowercase();
            let target = sid.trim();
            if !p.is_empty()
                && !target.is_empty()
                && (name_l == p || cmd_l.contains(&p))
                && best.is_none_or(|(blen, _)| p.len() > blen)
            {
                best = Some((p.len(), target));
            }
        }
        best.map_or(self.scenario_id.as_str(), |(_, s)| s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioOwner {
    Manual,
    GameMode,
    Cli,
}

impl ScenarioOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::GameMode => "game_mode",
            Self::Cli => "cli",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioFieldConflict {
    pub field: String,
    pub previous: String,
    pub expected_applied: String,
    pub observed_current: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScenarioRestoreReport {
    pub scenario_id: String,
    #[serde(default)]
    pub restored_fields: Vec<String>,
    #[serde(default)]
    pub conflicts: Vec<ScenarioFieldConflict>,
    #[serde(default)]
    pub failed_fields: Vec<(String, String)>,
}

/// Persistent snapshot written atomically BEFORE applying Game Mode or Scenario overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioSnapshot {
    pub version: u32,
    pub scenario_id: String,
    pub source: String,
    #[serde(default)]
    pub owner: Option<ScenarioOwner>,
    pub activated_ts: u64,
    #[serde(default)]
    pub pid: Option<u32>,
    pub prev_profile: Option<Profile>,
    pub prev_cpu_epp: Option<String>,
    pub prev_turbo_boost: Option<bool>,
    pub prev_ppt_limits: BTreeMap<String, i64>,
    pub prev_kbd_brightness: Option<u32>,
    pub prev_charge_limit: Option<i64>,
    #[serde(default)]
    pub applied_profile: Option<Profile>,
    #[serde(default)]
    pub applied_cpu_epp: Option<String>,
    #[serde(default)]
    pub applied_turbo_boost: Option<bool>,
    #[serde(default)]
    pub applied_ppt_limits: BTreeMap<String, i64>,
    #[serde(default)]
    pub applied_kbd_brightness: Option<u32>,
    #[serde(default)]
    pub applied_charge_limit: Option<i64>,
}

impl Default for ScenarioSnapshot {
    fn default() -> Self {
        Self {
            version: Self::VERSION,
            scenario_id: String::new(),
            source: "manual".into(),
            owner: Some(ScenarioOwner::Manual),
            activated_ts: 0,
            pid: None,
            prev_profile: None,
            prev_cpu_epp: None,
            prev_turbo_boost: None,
            prev_ppt_limits: BTreeMap::new(),
            prev_kbd_brightness: None,
            prev_charge_limit: None,
            applied_profile: None,
            applied_cpu_epp: None,
            applied_turbo_boost: None,
            applied_ppt_limits: BTreeMap::new(),
            applied_kbd_brightness: None,
            applied_charge_limit: None,
        }
    }
}

impl ScenarioSnapshot {
    pub const VERSION: u32 = 1;

    /// Resolve effective ownership, falling back to `source` for legacy snapshots.
    pub fn effective_owner(&self) -> ScenarioOwner {
        if let Some(owner) = self.owner {
            return owner;
        }
        match self.source.as_str() {
            "game_mode" => ScenarioOwner::GameMode,
            "cli" => ScenarioOwner::Cli,
            _ => ScenarioOwner::Manual,
        }
    }

    /// Build a narrowed snapshot retaining only the fields listed in `failed_fields`.
    pub fn unresolved_only(&self, failed_fields: &BTreeSet<String>) -> Option<Self> {
        if failed_fields.is_empty() {
            return None;
        }
        let mut next = Self {
            version: self.version,
            scenario_id: self.scenario_id.clone(),
            source: self.source.clone(),
            owner: self.owner,
            activated_ts: self.activated_ts,
            pid: self.pid,
            ..Default::default()
        };
        let mut any = false;
        if failed_fields.contains("profile") && self.prev_profile.is_some() {
            next.prev_profile = self.prev_profile;
            next.applied_profile = self.applied_profile;
            any = true;
        }
        if failed_fields.contains("cpu_epp") && self.prev_cpu_epp.is_some() {
            next.prev_cpu_epp = self.prev_cpu_epp.clone();
            next.applied_cpu_epp = self.applied_cpu_epp.clone();
            any = true;
        }
        if failed_fields.contains("turbo_boost") && self.prev_turbo_boost.is_some() {
            next.prev_turbo_boost = self.prev_turbo_boost;
            next.applied_turbo_boost = self.applied_turbo_boost;
            any = true;
        }
        if failed_fields.contains("kbd_brightness") && self.prev_kbd_brightness.is_some() {
            next.prev_kbd_brightness = self.prev_kbd_brightness;
            next.applied_kbd_brightness = self.applied_kbd_brightness;
            any = true;
        }
        if failed_fields.contains("charge_limit") && self.prev_charge_limit.is_some() {
            next.prev_charge_limit = self.prev_charge_limit;
            next.applied_charge_limit = self.applied_charge_limit;
            any = true;
        }
        for (k, &v) in &self.prev_ppt_limits {
            if failed_fields.contains(&format!("ppt:{k}")) || failed_fields.contains(k) {
                next.prev_ppt_limits.insert(k.clone(), v);
                if let Some(&av) = self.applied_ppt_limits.get(k) {
                    next.applied_ppt_limits.insert(k.clone(), av);
                }
                any = true;
            }
        }
        any.then_some(next)
    }
}

/// Hardware and runtime capabilities consulted when planning or executing a scenario.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioCapabilities {
    pub profile: bool,
    pub cpu_epp: bool,
    pub turbo_boost: bool,
    pub kbd_brightness: bool,
    pub charge_limit: bool,
    pub fan_curve_preset: bool,
    #[serde(default)]
    pub available_ppt_limits: BTreeSet<String>,
    pub service_running: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioFieldStatus {
    Planned,
    Applied,
    Skipped,
    Unchanged,
    Unavailable,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioFieldStep {
    pub field: String,
    pub label: String,
    pub requested: String,
    pub status: ScenarioFieldStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioPlan {
    pub scenario_id: String,
    pub scenario_name: String,
    pub profile: Profile,
    pub profile_only_fallback: bool,
    pub steps: Vec<ScenarioFieldStep>,
}

fn title_profile(p: Profile) -> &'static str {
    match p {
        Profile::Quiet => "Quiet",
        Profile::Balanced => "Balanced",
        Profile::Performance => "Performance",
    }
}

/// Build one shared capability-aware execution plan from a scenario and detected capabilities.
pub fn build_scenario_plan(sc: &PowerScenario, caps: &ScenarioCapabilities) -> ScenarioPlan {
    let profile_only_fallback = !caps.service_running;
    let mut steps = Vec::new();
    steps.push(ScenarioFieldStep {
        field: "profile".into(),
        label: "Profile".into(),
        requested: sc.profile.cli_name().into(),
        status: if caps.profile {
            ScenarioFieldStatus::Planned
        } else {
            ScenarioFieldStatus::Unavailable
        },
        detail: (!caps.profile).then(|| "platform profile unavailable".into()),
    });

    let push_opt = |steps: &mut Vec<ScenarioFieldStep>,
                    field: &str,
                    label: &str,
                    requested: String,
                    supported: bool,
                    unavail_reason: &str| {
        let (status, detail) = if profile_only_fallback {
            (
                ScenarioFieldStatus::Skipped,
                Some("requires background service".into()),
            )
        } else if supported {
            (ScenarioFieldStatus::Planned, None)
        } else {
            (
                ScenarioFieldStatus::Unavailable,
                Some(unavail_reason.to_string()),
            )
        };
        steps.push(ScenarioFieldStep {
            field: field.into(),
            label: label.into(),
            requested,
            status,
            detail,
        });
    };

    if let Some(ref preset) = sc.fan_curve_preset {
        push_opt(
            &mut steps,
            "fan_curve_preset",
            "Fan preset",
            preset.clone(),
            caps.fan_curve_preset,
            "no explicit fan-curve preset handler",
        );
    }
    if let Some(ref epp) = sc.cpu_epp {
        push_opt(
            &mut steps,
            "cpu_epp",
            "CPU efficiency",
            epp.clone(),
            caps.cpu_epp,
            "CPU EPP unavailable",
        );
    }
    if let Some(boost) = sc.turbo_boost {
        push_opt(
            &mut steps,
            "turbo_boost",
            "CPU boost",
            if boost { "on" } else { "off" }.into(),
            caps.turbo_boost,
            "CPU boost knob unavailable",
        );
    }
    if let Some(bri) = sc.kbd_brightness {
        push_opt(
            &mut steps,
            "kbd_brightness",
            "Keyboard brightness",
            bri.to_string(),
            caps.kbd_brightness,
            "keyboard backlight unavailable",
        );
    }
    if let Some(lim) = sc.charge_limit {
        push_opt(
            &mut steps,
            "charge_limit",
            "Charge limit",
            format!("{lim}%"),
            caps.charge_limit,
            "charge threshold unavailable",
        );
    }
    for (k, &v) in &sc.ppt_limits {
        push_opt(
            &mut steps,
            &format!("ppt:{k}"),
            k,
            v.to_string(),
            caps.available_ppt_limits.contains(k),
            "firmware power limit unavailable",
        );
    }

    ScenarioPlan {
        scenario_id: sc.id.clone(),
        scenario_name: sc.name.clone(),
        profile: sc.profile,
        profile_only_fallback,
        steps,
    }
}

impl ScenarioPlan {
    pub fn set_field_status(
        &mut self,
        field: &str,
        status: ScenarioFieldStatus,
        detail: Option<String>,
    ) {
        if let Some(step) = self.steps.iter_mut().find(|s| s.field == field) {
            step.status = status;
            step.detail = detail;
        }
    }

    /// Concise per-field human summary matching applied/skipped/unchanged/unavailable outcomes.
    pub fn summary_line(&self) -> String {
        let prof_name = title_profile(self.profile);
        if self.profile_only_fallback {
            let prof_step = self.steps.iter().find(|s| s.field == "profile");
            return match prof_step.map(|s| s.status) {
                Some(ScenarioFieldStatus::Failed) => {
                    format!("{prof_name} profile failed.")
                }
                Some(ScenarioFieldStatus::Unavailable) => {
                    format!("{prof_name} profile unavailable.")
                }
                _ => format!("Set {prof_name} profile only."),
            };
        }

        let mut parts = Vec::new();
        for step in &self.steps {
            let clause = if step.field == "profile" {
                match step.status {
                    ScenarioFieldStatus::Applied => format!("{prof_name} profile set."),
                    ScenarioFieldStatus::Planned => format!("{prof_name} profile."),
                    ScenarioFieldStatus::Unchanged => format!("{prof_name} profile unchanged."),
                    ScenarioFieldStatus::Skipped => format!("{prof_name} profile skipped."),
                    ScenarioFieldStatus::Unavailable => format!("{prof_name} profile unavailable."),
                    ScenarioFieldStatus::Failed => format!("{prof_name} profile failed."),
                }
            } else {
                let adj = match step.status {
                    ScenarioFieldStatus::Applied => {
                        format!("{} {} set.", step.label, step.requested)
                    }
                    ScenarioFieldStatus::Planned => format!("{} {}.", step.label, step.requested),
                    ScenarioFieldStatus::Unchanged => format!("{} unchanged.", step.label),
                    ScenarioFieldStatus::Skipped => format!("{} skipped.", step.label),
                    ScenarioFieldStatus::Unavailable => format!("{} unavailable.", step.label),
                    ScenarioFieldStatus::Failed => format!("{} failed.", step.label),
                };
                adj
            };
            parts.push(clause);
        }
        parts.join(" ")
    }
}

/// Build a collision-free lowercase ASCII preset ID (`<= 48` chars) from a display name.
pub fn slugify_scenario_id(name: &str, existing: &BTreeSet<String>) -> String {
    let mut base = String::with_capacity(name.len().min(36));
    let mut prev_dash = true;
    for ch in name.chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_ascii_alphanumeric() {
            base.push(low);
            prev_dash = false;
        } else if !prev_dash {
            base.push('-');
            prev_dash = true;
        }
        if base.len() >= 36 {
            break;
        }
    }
    let trimmed = base.trim_matches('-');
    let root = if trimmed.is_empty() {
        "preset"
    } else {
        trimmed
    };
    let builtin_ids: BTreeSet<String> = builtin_scenarios().into_iter().map(|s| s.id).collect();
    if !existing.contains(root) && !builtin_ids.contains(root) {
        return root.to_string();
    }
    for n in 2..1000u32 {
        let cand = format!("{root}-{n}");
        if !existing.contains(&cand) && !builtin_ids.contains(&cand) {
            return cand;
        }
    }
    format!("{root}-custom")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_scenario_id_avoids_builtin_and_existing_collisions() {
        let mut taken = BTreeSet::new();
        assert_eq!(slugify_scenario_id("Quiet Study", &taken), "quiet-study-2");
        assert_eq!(
            slugify_scenario_id("Travel Silent Mode!", &taken),
            "travel-silent-mode"
        );
        taken.insert("travel-silent-mode".into());
        assert_eq!(
            slugify_scenario_id("Travel Silent Mode!", &taken),
            "travel-silent-mode-2"
        );
        taken.insert("travel-silent-mode-2".into());
        assert_eq!(
            slugify_scenario_id("Travel Silent Mode!", &taken),
            "travel-silent-mode-3"
        );
        assert_eq!(slugify_scenario_id("   ", &taken), "preset");
    }
}
