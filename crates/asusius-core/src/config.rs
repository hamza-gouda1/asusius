// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::{flock, FlockOperation};
use rustix::process::getuid;
use serde::{Deserialize, Serialize};

use crate::error::{AsusiusError, Result};
use crate::scenarios::{builtin_scenarios, GameModeConfig, PowerScenario};

pub const CONFIG_VERSION: u32 = 1;
pub const HARDWARE_STATE_VERSION: u32 = 1;
pub const FAKE_ROOT_ENV: &str = "ASUSIUS_FAKE_ROOT";
pub const CONFIG_DIR_ENV: &str = "ASUSIUS_CONFIG_DIR";
pub const RUNTIME_DIR_ENV: &str = "ASUSIUS_RUNTIME_DIR";
pub const STATE_DIR_ENV: &str = "ASUSIUS_STATE_DIR";
pub const CACHE_DIR_ENV: &str = "ASUSIUS_CACHE_DIR";
pub const DISABLE_ASUSD_ENV: &str = "ASUSIUS_DISABLE_ASUSD";

pub const KNOWN_ARMOURY_ATTRS: &[&str] = &[
    "ppt_pl1_spl",
    "ppt_pl2_sppt",
    "ppt_pl3_fppt",
    "ppt_apu_sppt",
    "ppt_platform_sppt",
    "nv_tgp",
    "nv_base_tgp",
    "nv_dynamic_boost",
    "nv_temp_target",
    "panel_overdrive",
    "panel_hd_mode",
    "mini_led_mode",
    "screen_auto_brightness",
    "dgpu_disable",
    "gpu_mux_mode",
    "egpu_enable",
    "egpu_connected",
    "apu_mem",
    "charge_mode",
    "boot_sound",
    "mcu_powersave",
    "cores_performance",
    "cores_efficiency",
    "als_enable",
    "lid_resume",
];

pub fn asusd_disabled_by_env() -> bool {
    env::var(DISABLE_ASUSD_ENV)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn fake_root() -> Option<PathBuf> {
    env::var_os(FAKE_ROOT_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn config_dir() -> PathBuf {
    if let Some(p) = env::var_os(CONFIG_DIR_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(fake) = fake_root() {
        return fake.join("fake-config");
    }
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("asusius")
}

pub fn runtime_dir() -> PathBuf {
    if let Some(p) = env::var_os(RUNTIME_DIR_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(fake) = fake_root() {
        return fake.join("fake-runtime");
    }
    let base = env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| env::temp_dir().join(format!("asusius-{}", getuid().as_raw())));
    base.join("asusius")
}

pub fn state_dir() -> PathBuf {
    if let Some(p) = env::var_os(STATE_DIR_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(fake) = fake_root() {
        return fake.join("fake-cache");
    }
    let base = env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local").join("state"));
    base.join("asusius")
}

pub fn cache_dir() -> PathBuf {
    if let Some(p) = env::var_os(CACHE_DIR_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(fake) = fake_root() {
        return fake.join("fake-cache");
    }
    let base = env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"));
    base.join("asusius")
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default = "default_poll_s")]
    pub poll_s: f64,
    #[serde(default)]
    pub sync_ppd: bool,
    #[serde(default)]
    pub rules: Vec<serde_json::Value>,
}

fn default_true() -> bool {
    true
}

fn default_poll_s() -> f64 {
    2.0
}

impl Default for AutomationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dry_run: false,
            poll_s: 2.0,
            sync_ppd: false,
            rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectsNotificationsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_colour")]
    pub colour: String,
    #[serde(default = "default_flashes")]
    pub flashes: u32,
    #[serde(default = "default_duration_ms")]
    pub duration_ms: u32,
    #[serde(default)]
    pub apps: Vec<String>,
}

fn default_colour() -> String {
    "#ffffff".to_string()
}

fn default_flashes() -> u32 {
    2
}

fn default_duration_ms() -> u32 {
    900
}

impl Default for EffectsNotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            colour: default_colour(),
            flashes: 2,
            duration_ms: 900,
            apps: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectsConfig {
    #[serde(default)]
    pub active: Option<String>,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default = "default_max_write_hz")]
    pub max_write_hz: f64,
    #[serde(default = "default_smoothing_s")]
    pub smoothing_s: f64,
    #[serde(default)]
    pub params: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub notifications: EffectsNotificationsConfig,
}

fn default_fps() -> u32 {
    30
}

fn default_max_write_hz() -> f64 {
    10.0
}

fn default_smoothing_s() -> f64 {
    0.25
}

impl Default for EffectsConfig {
    fn default() -> Self {
        Self {
            active: None,
            fps: 30,
            max_write_hz: 10.0,
            smoothing_s: 0.25,
            params: BTreeMap::new(),
            notifications: EffectsNotificationsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdatesConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_interval_h")]
    pub interval_h: f64,
    #[serde(default = "default_true")]
    pub respect_metered: bool,
    #[serde(default = "default_true")]
    pub notify: bool,
    #[serde(default = "default_sources")]
    pub sources: BTreeMap<String, bool>,
    #[serde(default)]
    pub check_repos: bool,
    #[serde(default)]
    pub skip_unreachable: bool,
    #[serde(default)]
    pub repos: Vec<String>,
}

fn default_interval_h() -> f64 {
    6.0
}

fn default_sources() -> BTreeMap<String, bool> {
    ["apt", "snap", "flatpak", "firmware", "system"]
        .into_iter()
        .map(|s| (s.to_string(), true))
        .collect()
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_h: 6.0,
            respect_metered: true,
            notify: true,
            sources: default_sources(),
            check_repos: false,
            skip_unreachable: false,
            repos: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbdIdleConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_kbd_ac_s")]
    pub ac_timeout_s: u32,
    #[serde(default = "default_kbd_bat_s")]
    pub battery_timeout_s: u32,
    #[serde(default)]
    pub ac_brightness: Option<u32>,
    #[serde(default)]
    pub battery_brightness: Option<u32>,
}

fn default_kbd_ac_s() -> u32 {
    300
}

fn default_kbd_bat_s() -> u32 {
    60
}

impl Default for KbdIdleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            ac_timeout_s: default_kbd_ac_s(),
            battery_timeout_s: default_kbd_bat_s(),
            ac_brightness: None,
            battery_brightness: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DisplayAutoConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub connector: Option<String>,
    #[serde(default)]
    pub ac_hz: Option<f64>,
    #[serde(default)]
    pub battery_hz: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ConfigPatch {
    SetAutomationEnabled {
        expected: Option<bool>,
        value: bool,
    },
    SetAutomationDryRun {
        expected: Option<bool>,
        value: bool,
    },
    SetAutomationRules {
        expected: Option<Vec<serde_json::Value>>,
        rules: Vec<serde_json::Value>,
    },
    SetUpdatesEnabled {
        expected: Option<bool>,
        value: bool,
    },
    SetUpdatesSkipUnreachable {
        expected: Option<bool>,
        value: bool,
    },
    SetGameModeEnabled {
        expected: Option<bool>,
        value: bool,
    },
    SetGameMode {
        expected: Option<GameModeConfig>,
        value: GameModeConfig,
    },
    SetEffects {
        expected: Option<EffectsConfig>,
        value: EffectsConfig,
    },
    SetScenarios {
        expected: Option<Vec<PowerScenario>>,
        scenarios: Vec<PowerScenario>,
    },
    SetDisplayAuto {
        expected: Option<DisplayAutoConfig>,
        value: DisplayAutoConfig,
    },
    SetKbdIdle {
        expected: Option<KbdIdleConfig>,
        value: KbdIdleConfig,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub automation: AutomationConfig,
    #[serde(default)]
    pub effects: EffectsConfig,
    #[serde(default)]
    pub updates: UpdatesConfig,
    #[serde(default)]
    pub scenarios: Vec<PowerScenario>,
    #[serde(default)]
    pub game_mode: GameModeConfig,
    #[serde(default)]
    pub display: DisplayAutoConfig,
    #[serde(default)]
    pub kbd_idle: KbdIdleConfig,
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            automation: AutomationConfig::default(),
            effects: EffectsConfig::default(),
            updates: UpdatesConfig::default(),
            scenarios: Vec::new(),
            game_mode: GameModeConfig::default(),
            display: DisplayAutoConfig::default(),
            kbd_idle: KbdIdleConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn validate(&self) -> Result<()> {
        if self.version != CONFIG_VERSION {
            return Err(AsusiusError::Config(format!(
                "version: unsupported {} (expected {CONFIG_VERSION})",
                self.version
            )));
        }
        if !self.automation.poll_s.is_finite() || !(0.5..=60.0).contains(&self.automation.poll_s) {
            return Err(AsusiusError::Config(format!(
                "automation.poll_s: {} outside 0.5-60",
                self.automation.poll_s
            )));
        }
        if !(1..=60).contains(&self.effects.fps) {
            return Err(AsusiusError::Config("effects.fps: expected 1-60".into()));
        }
        if !self.effects.max_write_hz.is_finite()
            || !(0.5..=30.0).contains(&self.effects.max_write_hz)
        {
            return Err(AsusiusError::Config(
                "effects.max_write_hz: expected 0.5-30".into(),
            ));
        }
        if !self.effects.smoothing_s.is_finite() || !(0.0..=5.0).contains(&self.effects.smoothing_s)
        {
            return Err(AsusiusError::Config(
                "effects.smoothing_s: expected 0-5".into(),
            ));
        }
        if !self.updates.interval_h.is_finite() || !(6.0..=720.0).contains(&self.updates.interval_h)
        {
            return Err(AsusiusError::Config(
                "updates.interval_h: a number of hours from 6 to 720".into(),
            ));
        }
        if self.updates.repos.len() > 10 {
            return Err(AsusiusError::Config(
                "updates.repos: at most 10 entries".into(),
            ));
        }
        let mut seen = BTreeSet::new();
        for s in &self.scenarios {
            s.validate()?;
            if !seen.insert(s.id.clone()) {
                return Err(AsusiusError::Config(format!(
                    "scenarios: duplicate id {:?}",
                    s.id
                )));
            }
        }
        self.game_mode.validate()?;
        for (label, hz_opt) in [
            ("display.ac_hz", self.display.ac_hz),
            ("display.battery_hz", self.display.battery_hz),
        ] {
            if let Some(hz) = hz_opt {
                if !hz.is_finite() || !(24.0..=500.0).contains(&hz) {
                    return Err(AsusiusError::Config(format!(
                        "{label}: {hz} outside 24-500 Hz"
                    )));
                }
            }
        }
        for (label, secs) in [
            ("kbd_idle.ac_timeout_s", self.kbd_idle.ac_timeout_s),
            (
                "kbd_idle.battery_timeout_s",
                self.kbd_idle.battery_timeout_s,
            ),
        ] {
            if secs != 0 && !(10..=3600).contains(&secs) {
                return Err(AsusiusError::Config(format!(
                    "{label}: {secs} must be 0 (never) or 10-3600 seconds"
                )));
            }
        }
        for (label, bri) in [
            ("kbd_idle.ac_brightness", self.kbd_idle.ac_brightness),
            (
                "kbd_idle.battery_brightness",
                self.kbd_idle.battery_brightness,
            ),
        ] {
            if let Some(level) = bri {
                if level > 3 {
                    return Err(AsusiusError::Config(format!(
                        "{label}: {level} must be 0-3"
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let p = path.map(PathBuf::from).unwrap_or_else(config_path);
        let text = match fs::read_to_string(&p) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(AsusiusError::Config(format!("{}: {e}", p.display()))),
        };
        let cfg: Self = serde_json::from_str(&text)
            .map_err(|e| AsusiusError::Config(format!("{}: invalid JSON ({e})", p.display())))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn all_scenarios(&self) -> Vec<PowerScenario> {
        let mut by_id: BTreeMap<String, PowerScenario> = builtin_scenarios()
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();
        for custom in &self.scenarios {
            by_id.insert(custom.id.clone(), custom.clone());
        }
        by_id.into_values().collect()
    }

    /// Apply a single validated field-level patch under an exclusive file lock.
    /// Rejects conflicting same-field concurrent edits and never overwrites malformed files.
    pub fn apply_patch(path: Option<&Path>, patch: &ConfigPatch) -> Result<Self> {
        let p = path.map(PathBuf::from).unwrap_or_else(config_path);
        let parent = p
            .parent()
            .ok_or_else(|| AsusiusError::Config("config path has no parent directory".into()))?;
        let lock_name = format!(
            ".{}.lock",
            p.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("config.json")
        );
        let _guard = acquire_private_lock_blocking(&parent.join(lock_name))?;
        let mut cfg = Self::load(Some(&p))?;

        match patch {
            ConfigPatch::SetAutomationEnabled { expected, value } => {
                if let Some(exp) = expected {
                    if cfg.automation.enabled != *exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on automation.enabled: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.automation.enabled = *value;
            }
            ConfigPatch::SetAutomationDryRun { expected, value } => {
                if let Some(exp) = expected {
                    if cfg.automation.dry_run != *exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on automation.dry_run: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.automation.dry_run = *value;
            }
            ConfigPatch::SetAutomationRules { expected, rules } => {
                if let Some(exp) = expected {
                    if cfg.automation.rules != *exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on automation.rules: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.automation.rules = rules.clone();
            }
            ConfigPatch::SetUpdatesEnabled { expected, value } => {
                if let Some(exp) = expected {
                    if cfg.updates.enabled != *exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on updates.enabled: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.updates.enabled = *value;
            }
            ConfigPatch::SetUpdatesSkipUnreachable { expected, value } => {
                if let Some(exp) = expected {
                    if cfg.updates.skip_unreachable != *exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on updates.skip_unreachable: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.updates.skip_unreachable = *value;
            }
            ConfigPatch::SetGameModeEnabled { expected, value } => {
                if let Some(exp) = expected {
                    if cfg.game_mode.enabled != *exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on game_mode.enabled: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.game_mode.enabled = *value;
            }
            ConfigPatch::SetGameMode { expected, value } => {
                if let Some(exp) = expected {
                    if &cfg.game_mode != exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on game_mode: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.game_mode = value.clone();
            }
            ConfigPatch::SetEffects { expected, value } => {
                if let Some(exp) = expected {
                    if &cfg.effects != exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on effects: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.effects = value.clone();
            }
            ConfigPatch::SetScenarios {
                expected,
                scenarios,
            } => {
                if let Some(exp) = expected {
                    if &cfg.scenarios != exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on scenarios: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.scenarios = scenarios.clone();
            }
            ConfigPatch::SetDisplayAuto { expected, value } => {
                if let Some(exp) = expected {
                    if &cfg.display != exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on display: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.display = value.clone();
            }
            ConfigPatch::SetKbdIdle { expected, value } => {
                if let Some(exp) = expected {
                    if &cfg.kbd_idle != exp {
                        return Err(AsusiusError::Config(
                            "conflicting edit on kbd_idle: changed externally; refresh and retry"
                                .into(),
                        ));
                    }
                }
                cfg.kbd_idle = value.clone();
            }
        }

        cfg.validate()?;
        write_json_atomic(&p, &cfg, true)?;
        Ok(cfg)
    }
}

pub fn prepare_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    Ok(())
}

/// Atomically write JSON with 0600 mode and optional directory fsync.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T, sync: bool) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| AsusiusError::Io("path has no parent directory".into()))?;
    prepare_private_dir(parent)?;
    let body = serde_json::to_string_pretty(value)
        .map_err(|e| AsusiusError::Validation(format!("JSON encode failed: {e}")))?
        + "\n";
    let seq = {
        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    };
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("asusius"),
        std::process::id(),
        seq
    );
    let tmp_path = parent.join(tmp_name);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .mode(0o600)
            .open(&tmp_path)?;
        f.write_all(body.as_bytes())?;
        f.flush()?;
        if sync {
            f.sync_all()?;
        }
    }
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }
    if sync {
        let dir = File::open(parent)?;
        dir.sync_all()?;
    }
    Ok(())
}

/// Atomically persist a scenario recovery snapshot with file and directory fsync.
pub fn save_recovery_snapshot(
    path: &Path,
    snap: &crate::scenarios::ScenarioSnapshot,
) -> Result<()> {
    write_json_atomic(path, snap, true)
}

/// Move a malformed or unreadable scenario snapshot aside for inspection instead of deleting it.
pub fn preserve_malformed_snapshot(path: &Path, now_ts: u64) -> Option<PathBuf> {
    let parent = path.parent()?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("active-scenario");
    for n in 0..16u64 {
        let candidate = if n == 0 {
            parent.join(format!("{stem}.corrupt.{now_ts}.json"))
        } else {
            parent.join(format!("{stem}.corrupt.{now_ts}.{n}.json"))
        };
        if !candidate.exists() && fs::rename(path, &candidate).is_ok() {
            return Some(candidate);
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneShotChargeState {
    pub version: u32,
    pub restore_limit: i64,
    pub started_ts: i64,
    #[serde(default)]
    pub saw_hundred: bool,
}

pub fn one_shot_charge_path(st_dir: &Path) -> PathBuf {
    st_dir.join("one-shot-charge.json")
}

pub fn load_one_shot_charge_state(st_dir: &Path) -> Option<OneShotChargeState> {
    let raw = fs::read_to_string(one_shot_charge_path(st_dir)).ok()?;
    let st = serde_json::from_str::<OneShotChargeState>(&raw).ok()?;
    if crate::models::validate_charge_limit(st.restore_limit).is_err() || st.restore_limit >= 100 {
        return None;
    }
    Some(st)
}

pub fn save_one_shot_charge_state(st_dir: &Path, state: &OneShotChargeState) -> Result<()> {
    crate::models::validate_charge_limit(state.restore_limit)?;
    if state.restore_limit >= 100 {
        return Err(AsusiusError::Validation(
            "one-shot restore limit must be < 100%".into(),
        ));
    }
    write_json_atomic(&one_shot_charge_path(st_dir), state, true)
}

pub fn clear_one_shot_charge_state(st_dir: &Path) {
    let p = one_shot_charge_path(st_dir);
    if p.exists() {
        let _ = fs::remove_file(p);
    }
}

fn validate_space_uints(raw: &str, expected: usize, max_val: u64, what: &str) -> Result<()> {
    let parts: Vec<&str> = raw.split(' ').collect();
    if parts.len() != expected {
        return Err(AsusiusError::Validation(format!(
            "{what}: expected {expected} integers"
        )));
    }
    for tok in parts {
        if tok.is_empty() || tok.len() > 3 || !tok.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AsusiusError::Validation(format!(
                "{what}: invalid integer token {tok:?}"
            )));
        }
        let val = tok
            .parse::<u64>()
            .map_err(|_| AsusiusError::Validation(format!("{what}: invalid integer {tok:?}")))?;
        if val > max_val {
            return Err(AsusiusError::Validation(format!(
                "{what}: value {val} exceeds {max_val}"
            )));
        }
    }
    Ok(())
}

/// Persisted standalone hardware state restored by `asusiusd` on boot/resume when `asusd` is absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareState {
    #[serde(default = "default_hw_state_version")]
    pub version: u32,
    #[serde(default)]
    pub profile: Option<crate::models::Profile>,
    #[serde(default)]
    pub fan_curves: BTreeMap<String, Vec<crate::models::FanCurve>>,
    #[serde(default)]
    pub battery_limit: Option<i64>,
    #[serde(default)]
    pub kbd_brightness: Option<u32>,
    #[serde(default)]
    pub kbd_rgb_mode: Option<String>,
    #[serde(default)]
    pub kbd_rgb_state: Option<String>,
    #[serde(default)]
    pub armoury_attrs: BTreeMap<String, i64>,
    #[serde(default)]
    pub updated_ts: i64,
}

fn default_hw_state_version() -> u32 {
    HARDWARE_STATE_VERSION
}

impl Default for HardwareState {
    fn default() -> Self {
        Self {
            version: HARDWARE_STATE_VERSION,
            profile: None,
            fan_curves: BTreeMap::new(),
            battery_limit: None,
            kbd_brightness: None,
            kbd_rgb_mode: None,
            kbd_rgb_state: None,
            armoury_attrs: BTreeMap::new(),
            updated_ts: 0,
        }
    }
}

impl HardwareState {
    pub fn is_empty(&self) -> bool {
        self.profile.is_none()
            && self.fan_curves.is_empty()
            && self.battery_limit.is_none()
            && self.kbd_brightness.is_none()
            && self.kbd_rgb_mode.is_none()
            && self.kbd_rgb_state.is_none()
            && self.armoury_attrs.is_empty()
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != HARDWARE_STATE_VERSION {
            return Err(AsusiusError::Validation(format!(
                "hardware-state version {} unsupported (expected {HARDWARE_STATE_VERSION})",
                self.version
            )));
        }
        if let Some(lim) = self.battery_limit {
            crate::models::validate_charge_limit(lim)?;
        }
        if let Some(bri) = self.kbd_brightness {
            if bri > 255 {
                return Err(AsusiusError::Validation(format!(
                    "kbd_brightness {bri} exceeds 255"
                )));
            }
        }
        if let Some(ref mode) = self.kbd_rgb_mode {
            validate_space_uints(mode, 6, 255, "kbd_rgb_mode")?;
        }
        if let Some(ref state) = self.kbd_rgb_state {
            validate_space_uints(state, 5, 1, "kbd_rgb_state")?;
        }
        for (prof_key, curves) in &self.fan_curves {
            crate::models::Profile::parse(prof_key)?;
            for curve in curves {
                curve.validate()?;
            }
        }
        for attr in self.armoury_attrs.keys() {
            if !KNOWN_ARMOURY_ATTRS.contains(&attr.as_str()) {
                return Err(AsusiusError::Validation(format!(
                    "unknown armoury attribute {attr:?}"
                )));
            }
        }
        Ok(())
    }

    pub fn upsert_fan_curve(
        &mut self,
        profile: crate::models::Profile,
        curve: crate::models::FanCurve,
    ) {
        let entry = self
            .fan_curves
            .entry(profile.as_str().to_string())
            .or_default();
        if let Some(existing) = entry
            .iter_mut()
            .find(|c| c.fan.eq_ignore_ascii_case(&curve.fan))
        {
            *existing = curve;
        } else {
            entry.push(curve);
        }
    }
}

pub fn hardware_state_path(st_dir: &Path) -> PathBuf {
    st_dir.join("hardware-state.json")
}

pub fn load_hardware_state(st_dir: &Path) -> HardwareState {
    let raw = match fs::read_to_string(hardware_state_path(st_dir)) {
        Ok(r) => r,
        Err(_) => return HardwareState::default(),
    };
    match serde_json::from_str::<HardwareState>(&raw) {
        Ok(st) if st.validate().is_ok() => st,
        _ => HardwareState::default(),
    }
}

pub fn save_hardware_state(st_dir: &Path, state: &HardwareState) -> Result<()> {
    state.validate()?;
    write_json_atomic(&hardware_state_path(st_dir), state, true)
}

pub fn update_hardware_state<F: FnOnce(&mut HardwareState)>(
    st_dir: &Path,
    f: F,
) -> Result<HardwareState> {
    let path = hardware_state_path(st_dir);
    let _guard = acquire_private_lock_blocking(&st_dir.join(".hardware-state.lock"))?;
    let mut state = load_hardware_state(st_dir);
    f(&mut state);
    state.updated_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    state.validate()?;
    write_json_atomic(&path, &state, true)?;
    Ok(state)
}

pub fn acquire_private_lock(path: &Path) -> Result<Option<File>> {
    if let Some(parent) = path.parent() {
        prepare_private_dir(parent)?;
    }
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .mode(0o600)
        .open(path)?;
    match flock(&f, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(f)),
        Err(err) if err == rustix::io::Errno::WOULDBLOCK => Ok(None),
        Err(err) => Err(AsusiusError::Io(format!("flock failed: {err}"))),
    }
}

pub fn o_nofollow_flag() -> i32 {
    rustix::fs::OFlags::NOFOLLOW.bits() as i32
}

pub fn acquire_private_lock_blocking(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        prepare_private_dir(parent)?;
    }
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .mode(0o600)
        .open(path)?;
    flock(&f, FlockOperation::LockExclusive)
        .map_err(|err| AsusiusError::Io(format!("flock failed: {err}")))?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_auto_patch_validates_and_roundtrips() {
        let dir =
            std::env::temp_dir().join(format!("asusius-core-disp-auto-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("config.json");
        let patch = ConfigPatch::SetDisplayAuto {
            expected: Some(DisplayAutoConfig::default()),
            value: DisplayAutoConfig {
                enabled: true,
                connector: Some("eDP-1".into()),
                ac_hz: Some(165.0),
                battery_hz: Some(60.0),
            },
        };
        let saved = AppConfig::apply_patch(Some(&path), &patch).unwrap();
        assert!(saved.display.enabled);
        assert_eq!(saved.display.ac_hz, Some(165.0));
        assert_eq!(saved.display.battery_hz, Some(60.0));

        let bad_patch = ConfigPatch::SetDisplayAuto {
            expected: None,
            value: DisplayAutoConfig {
                enabled: true,
                connector: None,
                ac_hz: Some(999.0),
                battery_hz: Some(60.0),
            },
        };
        assert!(AppConfig::apply_patch(Some(&path), &bad_patch).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_shot_charge_state_roundtrips_validates_and_clears() {
        let dir = std::env::temp_dir().join(format!("asusius-core-oneshot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let st = OneShotChargeState {
            version: 1,
            restore_limit: 75,
            started_ts: 1_700_000_000,
            saw_hundred: false,
        };
        save_one_shot_charge_state(&dir, &st).unwrap();
        assert_eq!(load_one_shot_charge_state(&dir), Some(st));

        // 100% cannot be recorded as a restore baseline.
        let bad = OneShotChargeState {
            version: 1,
            restore_limit: 100,
            started_ts: 1_700_000_000,
            saw_hundred: false,
        };
        assert!(save_one_shot_charge_state(&dir, &bad).is_err());

        clear_one_shot_charge_state(&dir);
        assert_eq!(load_one_shot_charge_state(&dir), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hardware_state_roundtrips_and_rejects_invalid_fields() {
        let dir = std::env::temp_dir().join(format!("asusius-core-hwstate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let curve = crate::models::FanCurve::from_lists(
            "cpu",
            &[35, 45, 55, 65, 75, 85, 92, 98],
            &[20, 40, 75, 115, 155, 195, 230, 255],
            true,
        )
        .unwrap();
        let updated = update_hardware_state(&dir, |st| {
            st.profile = Some(crate::models::Profile::Performance);
            st.battery_limit = Some(80);
            st.kbd_brightness = Some(2);
            st.kbd_rgb_mode = Some("1 0 158 42 71 1".into());
            st.kbd_rgb_state = Some("1 1 1 0 1".into());
            st.armoury_attrs.insert("panel_overdrive".into(), 1);
            st.armoury_attrs.insert("gpu_mux_mode".into(), 1);
            st.armoury_attrs.insert("ppt_pl3_fppt".into(), 115);
            st.armoury_attrs.insert("boot_sound".into(), 0);
            st.armoury_attrs.insert("mini_led_mode".into(), 2);
            st.armoury_attrs.insert("apu_mem".into(), 4);
            st.armoury_attrs.insert("panel_hd_mode".into(), 1);
            st.armoury_attrs.insert("mcu_powersave".into(), 1);
            st.armoury_attrs.insert("egpu_enable".into(), 0);
            st.armoury_attrs.insert("cores_performance".into(), 8);
            st.armoury_attrs.insert("cores_efficiency".into(), 8);
            st.armoury_attrs.insert("als_enable".into(), 1);
            st.armoury_attrs.insert("lid_resume".into(), 1);
            st.upsert_fan_curve(crate::models::Profile::Performance, curve.clone());
        })
        .unwrap();
        assert_eq!(load_hardware_state(&dir), updated);

        assert!(crate::models::firmware_attr_requires_reboot("gpu_mux_mode"));
        assert!(crate::models::firmware_attr_requires_reboot("apu_mem"));
        assert!(crate::models::firmware_attr_requires_reboot(
            "panel_hd_mode"
        ));
        assert!(!crate::models::firmware_attr_requires_reboot("boot_sound"));
        assert!(crate::models::firmware_attr_read_only("nv_base_tgp"));
        assert!(crate::models::firmware_attr_read_only("egpu_connected"));
        assert!(!crate::models::firmware_attr_read_only("panel_overdrive"));
        assert_eq!(
            crate::models::firmware_attr_value_label("panel_hd_mode", "0"),
            "UHD (native)"
        );
        assert_eq!(
            crate::models::firmware_attr_value_label("apu_mem", "4"),
            "4 GB"
        );
        assert_eq!(
            crate::models::firmware_attr_value_label("mini_led_mode", "1"),
            "Mode 1"
        );
        assert_eq!(
            crate::models::firmware_attr_display_title("boot_sound", ""),
            "Boot POST sound"
        );

        let mut bad_attr = updated.clone();
        bad_attr.armoury_attrs.insert("not_allowed".into(), 1);
        assert!(save_hardware_state(&dir, &bad_attr).is_err());

        let mut bad_rgb = updated.clone();
        bad_rgb.kbd_rgb_mode = Some("1 0 256 0 0 0".into());
        assert!(save_hardware_state(&dir, &bad_rgb).is_err());

        let mut bad_state = updated.clone();
        bad_state.kbd_rgb_state = Some("1 1 2 0 1".into());
        assert!(save_hardware_state(&dir, &bad_state).is_err());

        assert_eq!(
            crate::models::Profile::from_throttle_policy_id(
                crate::models::Profile::Quiet.throttle_policy_id() as i64
            )
            .unwrap(),
            crate::models::Profile::Quiet
        );
        assert_eq!(
            crate::models::KbdEffect::default()
                .to_tuf_rgb_mode(true)
                .unwrap(),
            "1 0 142 42 68 1"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn kbd_idle_config_defaults_and_brightness_validation() {
        let legacy: KbdIdleConfig =
            serde_json::from_str(r#"{"enabled":true,"ac_timeout_s":120,"battery_timeout_s":45}"#)
                .unwrap();
        assert!(legacy.enabled);
        assert_eq!(legacy.ac_timeout_s, 120);
        assert_eq!(legacy.battery_timeout_s, 45);
        assert_eq!(legacy.ac_brightness, None);
        assert_eq!(legacy.battery_brightness, None);

        for level in 0..=3 {
            let mut cfg = AppConfig::default();
            cfg.kbd_idle.ac_brightness = Some(level);
            cfg.kbd_idle.battery_brightness = Some(level);
            assert!(cfg.validate().is_ok(), "level {level} should be valid");
        }

        let mut bad_ac = AppConfig::default();
        bad_ac.kbd_idle.ac_brightness = Some(4);
        assert!(bad_ac.validate().is_err());

        let mut bad_bat = AppConfig::default();
        bad_bat.kbd_idle.battery_brightness = Some(4);
        assert!(bad_bat.validate().is_err());
    }
}
