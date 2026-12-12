// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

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
            name: "Balanced".into(),
            description: "Responsive daily driver balancing thermals, acoustics, and boost.".into(),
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
        Ok(self)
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
}
