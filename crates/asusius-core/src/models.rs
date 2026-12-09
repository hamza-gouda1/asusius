// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{AsusiusError, Result};

/// Hardware and telemetry capabilities exposed by controllers and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Profile,
    PowerLimits,
    FirmwareAttributes,
    BatteryThreshold,
    BatteryHealth,
    GpuMode,
    KbdBrightness,
    KbdRgb,
    FanCurves,
    Telemetry,
}

impl Capability {
    pub const ALL: [Self; 10] = [
        Self::Profile,
        Self::PowerLimits,
        Self::FirmwareAttributes,
        Self::BatteryThreshold,
        Self::BatteryHealth,
        Self::GpuMode,
        Self::KbdBrightness,
        Self::KbdRgb,
        Self::FanCurves,
        Self::Telemetry,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::PowerLimits => "power_limits",
            Self::FirmwareAttributes => "firmware_attributes",
            Self::BatteryThreshold => "battery_threshold",
            Self::BatteryHealth => "battery_health",
            Self::GpuMode => "gpu_mode",
            Self::KbdBrightness => "kbd_brightness",
            Self::KbdRgb => "kbd_rgb",
            Self::FanCurves => "fan_curves",
            Self::Telemetry => "telemetry",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapStatus {
    pub available: bool,
    #[serde(default)]
    pub reason: String,
}

impl CapStatus {
    pub fn ok() -> Self {
        Self {
            available: true,
            reason: String::new(),
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Quiet,
    Balanced,
    Performance,
}

impl Profile {
    pub const ALL: [Self; 3] = [Self::Quiet, Self::Balanced, Self::Performance];

    pub fn parse(text: &str) -> Result<Self> {
        let key = text.trim().to_ascii_lowercase().replace('_', "-");
        match key.as_str() {
            "low-power" | "power-saver" | "cool" | "silent" | "quiet" => Ok(Self::Quiet),
            "balanced" | "balanced-performance" => Ok(Self::Balanced),
            "performance" => Ok(Self::Performance),
            _ => Err(AsusiusError::Validation(format!(
                "unknown profile {text:?}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    pub fn asusd_id(self) -> u32 {
        match self {
            Self::Balanced => 0,
            Self::Performance => 1,
            Self::Quiet => 2,
        }
    }

    pub fn from_asusd_id(id: u32) -> Result<Self> {
        match id {
            0 => Ok(Self::Balanced),
            1 => Ok(Self::Performance),
            2 | 3 => Ok(Self::Quiet),
            _ => Err(AsusiusError::Validation(format!(
                "unknown asusd profile id {id}"
            ))),
        }
    }

    pub fn ppd_name(self) -> &'static str {
        match self {
            Self::Quiet => "power-saver",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    pub fn cli_name(self) -> &'static str {
        match self {
            Self::Quiet => "Quiet",
            Self::Balanced => "Balanced",
            Self::Performance => "Performance",
        }
    }
}

/// supergfxd GfxMode numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuMode {
    Hybrid = 0,
    Integrated = 1,
    NvidiaNoModeset = 2,
    Vfio = 3,
    AsusEgpu = 4,
    AsusMuxDgpu = 5,
    None = 6,
}

impl GpuMode {
    pub fn from_u32(v: u32) -> Result<Self> {
        match v {
            0 => Ok(Self::Hybrid),
            1 => Ok(Self::Integrated),
            2 => Ok(Self::NvidiaNoModeset),
            3 => Ok(Self::Vfio),
            4 => Ok(Self::AsusEgpu),
            5 => Ok(Self::AsusMuxDgpu),
            6 => Ok(Self::None),
            _ => Err(AsusiusError::Validation(format!("unknown GPU mode id {v}"))),
        }
    }

    pub fn parse_name(text: &str) -> Result<Self> {
        match text.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "hybrid" => Ok(Self::Hybrid),
            "integrated" => Ok(Self::Integrated),
            "nvidia_no_modeset" => Ok(Self::NvidiaNoModeset),
            "vfio" => Ok(Self::Vfio),
            "asus_egpu" => Ok(Self::AsusEgpu),
            "asus_mux_dgpu" | "ultimate" => Ok(Self::AsusMuxDgpu),
            "none" => Ok(Self::None),
            _ => Err(AsusiusError::Validation(format!(
                "unknown GPU mode {text:?}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::Integrated => "integrated",
            Self::NvidiaNoModeset => "nvidia_no_modeset",
            Self::Vfio => "vfio",
            Self::AsusEgpu => "asus_egpu",
            Self::AsusMuxDgpu => "asus_mux_dgpu",
            Self::None => "none",
        }
    }
}

/// supergfxd GfxUserAction numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuAction {
    Logout = 0,
    Reboot = 1,
    SwitchToIntegrated = 2,
    AsusEgpuDisable = 3,
    Nothing = 4,
}

impl GpuAction {
    pub fn from_u32(v: u32) -> Result<Self> {
        match v {
            0 => Ok(Self::Logout),
            1 => Ok(Self::Reboot),
            2 => Ok(Self::SwitchToIntegrated),
            3 => Ok(Self::AsusEgpuDisable),
            4 => Ok(Self::Nothing),
            _ => Err(AsusiusError::Validation(format!(
                "unknown GPU action id {v}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuStatus {
    pub mode: GpuMode,
    pub supported: Vec<GpuMode>,
    pub pending_mode: Option<GpuMode>,
    pub pending_action: Option<GpuAction>,
    pub dgpu_power: Option<String>,
}

/// An integer firmware attribute whose firmware min/max are hard bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerLimit {
    pub name: String,
    pub current: Option<i64>,
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub default: Option<i64>,
    #[serde(default = "default_increment")]
    pub increment: i64,
    #[serde(default)]
    pub display_name: String,
}

fn default_increment() -> i64 {
    1
}

impl PowerLimit {
    pub fn bounded(&self) -> bool {
        matches!((self.min, self.max), (Some(lo), Some(hi)) if lo >= 0 && lo <= hi)
    }

    pub fn clamp(&self, value: i64) -> Result<i64> {
        if !self.bounded() {
            return Err(AsusiusError::Validation(format!(
                "{}: firmware bounds unknown, refusing to guess",
                self.name
            )));
        }
        let (lo, hi) = (self.min.unwrap_or(0), self.max.unwrap_or(0));
        let mut clamped = value.clamp(lo, hi);
        if self.increment > 1 {
            let offset = clamped - lo;
            clamped = lo + (offset / self.increment) * self.increment;
        }
        Ok(clamped)
    }

    pub fn validate(&self, value: i64) -> Result<i64> {
        let (Some(lo), Some(hi)) = (self.min, self.max) else {
            return Err(AsusiusError::Validation(format!(
                "{}: firmware bounds unknown, refusing to write",
                self.name
            )));
        };
        if lo < 0 || lo > hi {
            return Err(AsusiusError::Validation(format!(
                "{}: firmware bounds unknown, refusing to write",
                self.name
            )));
        }
        if value < lo || value > hi {
            return Err(AsusiusError::Validation(format!(
                "{}: {} outside [{}, {}]",
                self.name, value, lo, hi
            )));
        }
        if self.increment > 1 && (value - lo) % self.increment != 0 {
            return Err(AsusiusError::Validation(format!(
                "{}: {} not a multiple of step {}",
                self.name, value, self.increment
            )));
        }
        Ok(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareAttribute {
    pub name: String,
    #[serde(rename = "type")]
    pub attr_type: String,
    pub current: Option<serde_json::Value>,
    #[serde(default)]
    pub possible_values: Vec<String>,
    #[serde(default)]
    pub display_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanPoint {
    pub temp: i64,
    pub pwm: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCurve {
    pub fan: String,
    pub points: Vec<FanPoint>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl FanCurve {
    pub const N_POINTS: usize = 8;
    pub const TEMP_RANGE: (i64, i64) = (20, 110);
    pub const PWM_RANGE: (i64, i64) = (0, 255);
    /// Minimum duty floor enforced for agent-authored curves at >= 85 C.
    pub const AGENT_HOT_TEMP_C: i64 = 85;
    pub const AGENT_HOT_MIN_PWM: i64 = 128;

    pub fn from_lists(
        fan: impl Into<String>,
        temps: &[i64],
        pwms: &[i64],
        enabled: bool,
    ) -> Result<Self> {
        if temps.len() != pwms.len() {
            return Err(AsusiusError::Validation(
                "temps and pwms differ in length".into(),
            ));
        }
        let points = temps
            .iter()
            .zip(pwms.iter())
            .map(|(&temp, &pwm)| FanPoint { temp, pwm })
            .collect();
        Ok(Self {
            fan: fan.into(),
            points,
            enabled,
        })
    }

    pub fn validate(&self) -> Result<&Self> {
        if self.points.len() != Self::N_POINTS {
            return Err(AsusiusError::Validation(format!(
                "{}: need exactly {} points",
                self.fan,
                Self::N_POINTS
            )));
        }
        let (lo_t, hi_t) = Self::TEMP_RANGE;
        let (lo_p, hi_p) = Self::PWM_RANGE;
        let mut prev: Option<FanPoint> = None;
        for (idx, p) in self.points.iter().enumerate() {
            let i = idx + 1;
            if p.temp < lo_t || p.temp > hi_t {
                return Err(AsusiusError::Validation(format!(
                    "{}: point {} temp {} outside {}-{}",
                    self.fan, i, p.temp, lo_t, hi_t
                )));
            }
            if p.pwm < lo_p || p.pwm > hi_p {
                return Err(AsusiusError::Validation(format!(
                    "{}: point {} pwm {} outside {}-{}",
                    self.fan, i, p.pwm, lo_p, hi_p
                )));
            }
            if let Some(prev_pt) = prev {
                if p.temp <= prev_pt.temp {
                    return Err(AsusiusError::Validation(format!(
                        "{}: temps must strictly increase (point {})",
                        self.fan, i
                    )));
                }
                if p.pwm < prev_pt.pwm {
                    return Err(AsusiusError::Validation(format!(
                        "{}: pwm must not decrease (point {})",
                        self.fan, i
                    )));
                }
            }
            prev = Some(*p);
        }
        Ok(self)
    }

    pub fn validate_for_agent(&self) -> Result<&Self> {
        self.validate()?;
        for (idx, p) in self.points.iter().enumerate() {
            if p.temp >= Self::AGENT_HOT_TEMP_C && p.pwm < Self::AGENT_HOT_MIN_PWM {
                return Err(AsusiusError::Validation(format!(
                    "{}: point {} at {}C must keep PWM >= {} for thermal safety",
                    self.fan,
                    idx + 1,
                    p.temp,
                    Self::AGENT_HOT_MIN_PWM
                )));
            }
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatteryHealth {
    pub energy_full_uwh: i64,
    pub energy_full_design_uwh: i64,
    pub cycle_count: Option<i64>,
}

impl BatteryHealth {
    pub fn wear_percent(&self) -> Result<f64> {
        if self.energy_full_design_uwh <= 0 {
            return Err(AsusiusError::Validation(
                "design energy must be positive".into(),
            ));
        }
        let wear =
            (1.0 - (self.energy_full_uwh as f64) / (self.energy_full_design_uwh as f64)) * 100.0;
        Ok((wear.max(0.0) * 10.0).round() / 10.0)
    }

    pub fn health_percent(&self) -> Result<f64> {
        let wear = self.wear_percent()?;
        Ok(((100.0 - wear) * 10.0).round() / 10.0)
    }
}

pub fn validate_charge_limit(percent: i64) -> Result<i64> {
    if !(20..=100).contains(&percent) {
        return Err(AsusiusError::Validation(format!(
            "charge limit must be between 20 and 100, got {percent}"
        )));
    }
    Ok(percent)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Telemetry {
    pub timestamp: f64,
    pub cpu_temp_c: Option<f64>,
    #[serde(default)]
    pub fan_rpm: BTreeMap<String, u32>,
    pub gpu_temp_c: Option<f64>,
    pub gpu_power_w: Option<f64>,
    pub gpu_util_pct: Option<f64>,
    pub battery_power_w: Option<f64>,
    pub battery_status: Option<String>,
    pub battery_percent: Option<u8>,
    pub profile: Option<Profile>,
    pub cpu_power_w: Option<f64>,
    pub gpu_runtime: Option<String>,
}

pub const TUF_DEVICE_TYPE: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbdEffect {
    pub mode: u32,
    #[serde(default)]
    pub zone: u32,
    #[serde(default = "default_colour1")]
    pub colour1: [u8; 3],
    #[serde(default)]
    pub colour2: [u8; 3],
    #[serde(default = "default_speed")]
    pub speed: u32,
    #[serde(default)]
    pub direction: u32,
}

impl Default for KbdEffect {
    fn default() -> Self {
        Self {
            mode: 0,
            zone: 0,
            colour1: default_colour1(),
            colour2: [0, 0, 0],
            speed: default_speed(),
            direction: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KbdRgbState {
    pub mode: u32,
    pub mode_data: KbdEffect,
    #[serde(default)]
    pub supported_modes: Vec<u32>,
    #[serde(default)]
    pub device_type: u32,
    #[serde(default)]
    pub brightness: u32,
    #[serde(default)]
    pub supported_brightness: Vec<u32>,
    #[serde(default)]
    pub builtins: BTreeMap<u32, KbdEffect>,
}

impl Default for KbdRgbState {
    fn default() -> Self {
        Self {
            mode: 0,
            mode_data: KbdEffect::default(),
            supported_modes: vec![0, 1, 2, 10],
            device_type: TUF_DEVICE_TYPE,
            brightness: 3,
            supported_brightness: vec![0, 1, 2, 3],
            builtins: BTreeMap::new(),
        }
    }
}

pub fn aura_speed_from_name(name: &str) -> u32 {
    match name.trim().to_ascii_lowercase().as_str() {
        "low" => 0,
        "med" | "medium" => 1,
        "high" => 2,
        _ => 1,
    }
}

pub fn aura_direction_from_name(name: &str) -> u32 {
    match name.trim().to_ascii_lowercase().as_str() {
        "right" => 0,
        "left" => 1,
        "up" => 2,
        "down" => 3,
        _ => 0,
    }
}

fn default_colour1() -> [u8; 3] {
    [142, 42, 68]
}

fn default_speed() -> u32 {
    1
}

impl KbdEffect {
    pub fn validate(&self) -> Result<&Self> {
        if self.mode > 255 || self.zone > 255 || self.speed > 255 || self.direction > 255 {
            return Err(AsusiusError::Validation(
                "keyboard effect fields must be <= 255".into(),
            ));
        }
        Ok(self)
    }
}

pub fn aura_mode_name(id: u32) -> Option<&'static str> {
    match id {
        0 => Some("Static"),
        1 => Some("Breathe"),
        2 => Some("Colour cycle"),
        3 => Some("Rainbow wave"),
        4 => Some("Star"),
        5 => Some("Rain"),
        6 => Some("Highlight"),
        7 => Some("Laser"),
        8 => Some("Ripple"),
        10 => Some("Pulse"),
        11 => Some("Comet"),
        12 => Some("Flash"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateItem {
    pub id: String,
    pub source: String,
    pub name: String,
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub available: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub security: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub needs_reboot: bool,
    #[serde(default = "default_none_method")]
    pub apply_method: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn default_none_method() -> String {
    "none".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceResult {
    pub source: String,
    #[serde(default = "default_true")]
    pub available: bool,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub items: Vec<UpdateItem>,
    #[serde(default)]
    pub info: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub duration_s: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateReport {
    #[serde(default)]
    pub checked_ts: f64,
    #[serde(default)]
    pub sources: Vec<SourceResult>,
    #[serde(default)]
    pub reboot_required: bool,
    #[serde(default)]
    pub reboot_reasons: Vec<String>,
    #[serde(default)]
    pub fake: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoProbeResult {
    pub origin_url: String,
    pub host: String,
    pub reachable: bool,
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub skipped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdvisoryKind {
    Cve,
    Usn,
    Ghsa,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityAdvisory {
    pub kind: AdvisoryKind,
    pub id: String,
    pub url: String,
}

static CVE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bCVE-\d{4}-\d{4,7}\b").expect("valid CVE regex"));
static USN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bUSN-\d{3,6}-\d{1,3}\b").expect("valid USN regex"));
static GHSA_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\bGHSA-[23456789cfghjmpqrvwx]{4}-[23456789cfghjmpqrvwx]{4}-[23456789cfghjmpqrvwx]{4}\b",
    )
    .expect("valid GHSA regex")
});

/// Extract strictly validated CVE, USN, and GHSA advisories from sanitized text.
pub fn extract_security_advisories(text: &str) -> Vec<SecurityAdvisory> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for m in CVE_RE.find_iter(text) {
        let id = m.as_str().to_string();
        if seen.insert(id.clone()) {
            out.push(SecurityAdvisory {
                kind: AdvisoryKind::Cve,
                url: format!("https://nvd.nist.gov/vuln/detail/{id}"),
                id,
            });
        }
    }
    for m in USN_RE.find_iter(text) {
        let id = m.as_str().to_string();
        if seen.insert(id.clone()) {
            out.push(SecurityAdvisory {
                kind: AdvisoryKind::Usn,
                url: format!("https://ubuntu.com/security/notices/{id}"),
                id,
            });
        }
    }
    for m in GHSA_RE.find_iter(text) {
        let id = m.as_str().to_string();
        if seen.insert(id.clone()) {
            out.push(SecurityAdvisory {
                kind: AdvisoryKind::Ghsa,
                url: format!("https://github.com/advisories/{id}"),
                id,
            });
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangelogEntry {
    pub package: String,
    pub source: String,
    #[serde(default)]
    pub from_version: Option<String>,
    #[serde(default)]
    pub to_version: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub advisories: Vec<SecurityAdvisory>,
    #[serde(default)]
    pub fetched_ts: u64,
}
