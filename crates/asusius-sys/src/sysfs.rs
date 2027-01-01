// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use asusius_core::config::FAKE_ROOT_ENV;
use asusius_core::models::{
    firmware_attr_read_only, firmware_attr_requires_reboot, validate_charge_limit, BatteryHealth,
    CapStatus, Capability, FanCurve, FanPoint, FirmwareAttribute, PowerLimit, Profile,
};
use asusius_core::quirks::DmiInfo;
use asusius_core::{AsusiusError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PciDisplayDevice {
    pub addr: String,
    pub dir: PathBuf,
    pub vendor: String,
    pub device: String,
    pub driver: Option<String>,
    pub boot_vga: Option<String>,
}

/// Parsed coexistence flags from optional `/etc/asusd/asusd.ron` that can contend
/// with Asusius or `power-profiles-daemon` on AC/battery transitions.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AsusdCoexistenceWarning {
    pub change_profile_on_ac: bool,
    pub change_profile_on_battery: bool,
    pub ac_profile: Option<String>,
    pub battery_profile: Option<String>,
    pub linked_epp: bool,
}

impl AsusdCoexistenceWarning {
    pub fn has_conflict(&self) -> bool {
        self.change_profile_on_ac || self.change_profile_on_battery
    }

    pub fn summary(&self) -> String {
        let mut flags = Vec::new();
        if self.change_profile_on_ac {
            match self.ac_profile.as_deref() {
                Some(p) => flags.push(format!("AC -> {p}")),
                None => flags.push("AC override".into()),
            }
        }
        if self.change_profile_on_battery {
            match self.battery_profile.as_deref() {
                Some(p) => flags.push(format!("battery -> {p}")),
                None => flags.push("battery override".into()),
            }
        }
        format!(
            "asusd.ron overrides platform profile ({})",
            flags.join(", ")
        )
    }
}

fn find_ron_field_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(after_key) = trimmed.strip_prefix(key) {
            if let Some(after_colon) = after_key.trim_start().strip_prefix(':') {
                return Some(after_colon.trim_start());
            }
        }
    }
    None
}

fn parse_ron_bool(text: &str, key: &str) -> Option<bool> {
    let tail = find_ron_field_value(text, key)?;
    if tail.starts_with("true") {
        Some(true)
    } else if tail.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn parse_ron_ident_value(text: &str, key: &str) -> Option<String> {
    let tail = find_ron_field_value(text, key)?;
    let val: String = tail
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!val.is_empty()).then_some(val)
}

fn parse_ron_i64(text: &str, key: &str) -> Option<i64> {
    let tail = find_ron_field_value(text, key)?;
    let val: String = tail
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    val.parse::<i64>().ok()
}

/// Pure parser for `/etc/asusd/asusd.ron` `charge_control_end_threshold` (validated to `20..=100`).
pub fn parse_asusd_ron_charge_limit(text: &str) -> Option<i64> {
    parse_ron_i64(text, "charge_control_end_threshold").filter(|v| (20..=100).contains(v))
}

/// Read `<root>/etc/asusd/asusd.ron` and return its configured battery charge limit when valid.
pub fn read_asusd_ron_charge_limit(root: &Path) -> Option<i64> {
    let text = fs::read_to_string(root.join("etc/asusd/asusd.ron")).ok()?;
    parse_asusd_ron_charge_limit(&text)
}

/// Pure parser for `/etc/asusd/asusd.ron` AC/battery profile override flags.
pub fn parse_asusd_ron_coexistence(text: &str) -> AsusdCoexistenceWarning {
    AsusdCoexistenceWarning {
        change_profile_on_ac: parse_ron_bool(text, "change_platform_profile_on_ac")
            .unwrap_or(false),
        change_profile_on_battery: parse_ron_bool(text, "change_platform_profile_on_battery")
            .unwrap_or(false),
        ac_profile: parse_ron_ident_value(text, "platform_profile_on_ac"),
        battery_profile: parse_ron_ident_value(text, "platform_profile_on_battery"),
        linked_epp: parse_ron_bool(text, "platform_profile_linked_epp").unwrap_or(false),
    }
}

/// Read `<root>/etc/asusd/asusd.ron` and return a coexistence warning if AC or battery
/// profile overrides are enabled.
pub fn read_asusd_coexistence_warning(root: &Path) -> Option<AsusdCoexistenceWarning> {
    let text = fs::read_to_string(root.join("etc/asusd/asusd.ron")).ok()?;
    let warn = parse_asusd_ron_coexistence(&text);
    warn.has_conflict().then_some(warn)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CpuTuningState {
    pub turbo_boost: Option<bool>,
    pub epp: Option<String>,
    pub epp_choices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileSource {
    AcpiPlatformProfile {
        rel_profile: String,
        rel_choices: String,
    },
    PlatformProfileClass {
        rel_profile: String,
        rel_choices: String,
    },
    ThrottleThermalPolicy {
        rel_policy: String,
    },
    FanBoostMode {
        rel_policy: String,
    },
}

impl ProfileSource {
    pub fn label(&self) -> &'static str {
        match self {
            Self::AcpiPlatformProfile { .. } => "platform_profile",
            Self::PlatformProfileClass { .. } => "platform-profile",
            Self::ThrottleThermalPolicy { .. } => "throttle_thermal_policy",
            Self::FanBoostMode { .. } => "fan_boost_mode",
        }
    }
}

struct NbWmiAttrSpec {
    name: &'static str,
    leaf: &'static str,
    writable: bool,
    possible_values: &'static [&'static str],
    display_name: &'static str,
}

/// Verified upstream `asus-wmi.c` sysfs fallback leaves under `/sys/devices/platform/asus-nb-wmi/`.
const NB_WMI_ATTR_SPECS: &[NbWmiAttrSpec] = &[
    NbWmiAttrSpec {
        name: "panel_overdrive",
        leaf: "panel_od",
        writable: true,
        possible_values: &["0", "1"],
        display_name: "Set the panel refresh overdrive",
    },
    NbWmiAttrSpec {
        name: "boot_sound",
        leaf: "boot_sound",
        writable: true,
        possible_values: &["0", "1"],
        display_name: "Set the boot POST sound",
    },
    NbWmiAttrSpec {
        name: "mcu_powersave",
        leaf: "mcu_powersave",
        writable: true,
        possible_values: &["0", "1"],
        display_name: "Set MCU powersaving mode",
    },
    NbWmiAttrSpec {
        name: "mini_led_mode",
        leaf: "mini_led_mode",
        writable: true,
        possible_values: &["0", "1", "2"],
        display_name: "Set the mini-LED backlight mode",
    },
    NbWmiAttrSpec {
        name: "dgpu_disable",
        leaf: "dgpu_disable",
        writable: true,
        possible_values: &["0", "1"],
        display_name: "Disable the dGPU",
    },
    NbWmiAttrSpec {
        name: "gpu_mux_mode",
        leaf: "gpu_mux_mode",
        writable: true,
        possible_values: &["0", "1"],
        display_name: "Set the GPU display MUX mode",
    },
    NbWmiAttrSpec {
        name: "egpu_enable",
        leaf: "egpu_enable",
        writable: true,
        possible_values: &["0", "1"],
        display_name: "Enable the eGPU",
    },
    NbWmiAttrSpec {
        name: "egpu_connected",
        leaf: "egpu_connected",
        writable: false,
        possible_values: &["0", "1"],
        display_name: "Show the eGPU connection status",
    },
    NbWmiAttrSpec {
        name: "charge_mode",
        leaf: "charge_mode",
        writable: false,
        possible_values: &["0", "1", "2"],
        display_name: "Show the current mode of charging",
    },
    NbWmiAttrSpec {
        name: "als_enable",
        leaf: "als_enable",
        writable: true,
        possible_values: &["0", "1"],
        display_name: "Ambient light sensor",
    },
    NbWmiAttrSpec {
        name: "lid_resume",
        leaf: "lid_resume",
        writable: true,
        possible_values: &["0", "1"],
        display_name: "Wake on lid open",
    },
];

fn find_nb_wmi_attr_spec(name: &str) -> Option<&'static NbWmiAttrSpec> {
    NB_WMI_ATTR_SPECS.iter().find(|s| s.name == name)
}

fn file_has_write_bits(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| (m.permissions().mode() & 0o222) != 0)
        .unwrap_or(false)
}

fn parse_possible_values_trimmed(raw: &str) -> Vec<String> {
    raw.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn nb_wmi_possible_values(nb_dir: &Path, spec: &NbWmiAttrSpec) -> Vec<String> {
    if spec.name == "mini_led_mode" {
        if let Some(raw) = read_trimmed(&nb_dir.join("available_mini_led_mode")) {
            let vals: Vec<String> = raw
                .split(|c: char| c == ';' || c.is_ascii_whitespace())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            if !vals.is_empty() {
                return vals;
            }
        }
    }
    spec.possible_values
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

fn validate_space_uints_sysfs(raw: &str, expected: usize, max_val: u64, what: &str) -> Result<()> {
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

const KNOWN_EPP_CHOICES: [&str; 5] = [
    "default",
    "performance",
    "balance_performance",
    "balance_power",
    "power",
];

#[derive(Debug, Clone)]
pub struct SysfsBackend {
    root: PathBuf,
}

impl SysfsBackend {
    pub fn from_env() -> Self {
        let root = env::var_os(FAKE_ROOT_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        Self { root }
    }

    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Construct a simulated backend root, refusing host `/` so simulation can never mutate host sysfs.
    pub fn with_simulated_root(root: impl Into<PathBuf>) -> Result<Self> {
        let p = root.into();
        if p == Path::new("/") || p.as_os_str().is_empty() {
            return Err(AsusiusError::Validation(
                "simulation mode refuses host '/' root".into(),
            ));
        }
        Ok(Self { root: p })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn is_fake(&self) -> bool {
        self.root != Path::new("/")
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel.trim_start_matches('/'))
    }

    fn read_str(&self, rel: &str) -> Option<String> {
        read_trimmed(&self.p(rel))
    }

    fn write_sysfs(&self, rel: &str, value: &str) -> Result<()> {
        let path = self.p(rel);
        match fs::write(&path, value) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(AsusiusError::PrivilegeRequired(format!(
                    "no permission to write {}",
                    path.display()
                )))
            }
            Err(e) => Err(AsusiusError::Backend(format!(
                "write to {} failed: {e}",
                path.display()
            ))),
        }
    }

    pub fn profile_source(&self) -> Option<ProfileSource> {
        let acpi = "sys/firmware/acpi/platform_profile";
        if self.p(acpi).exists() {
            return Some(ProfileSource::AcpiPlatformProfile {
                rel_profile: acpi.to_string(),
                rel_choices: "sys/firmware/acpi/platform_profile_choices".to_string(),
            });
        }
        let plat_dir = self.p("sys/devices/platform");
        if let Ok(rd) = fs::read_dir(&plat_dir) {
            let mut drvs: Vec<String> = rd
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect();
            drvs.sort_by_key(|d| (d != "asus-nb-wmi", d.clone()));
            for drv in drvs {
                let pp_dir = plat_dir.join(&drv).join("platform-profile");
                let Ok(prd) = fs::read_dir(&pp_dir) else {
                    continue;
                };
                let mut profs: Vec<String> = prd
                    .filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .filter(|n| {
                        n.strip_prefix("platform-profile-")
                            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                    })
                    .collect();
                profs.sort();
                for prof in profs {
                    let rel_profile =
                        format!("sys/devices/platform/{drv}/platform-profile/{prof}/profile");
                    if self.p(&rel_profile).exists() {
                        return Some(ProfileSource::PlatformProfileClass {
                            rel_profile,
                            rel_choices: format!(
                                "sys/devices/platform/{drv}/platform-profile/{prof}/choices"
                            ),
                        });
                    }
                }
            }
        }
        let ttp = "sys/devices/platform/asus-nb-wmi/throttle_thermal_policy";
        if self.p(ttp).exists() {
            return Some(ProfileSource::ThrottleThermalPolicy {
                rel_policy: ttp.to_string(),
            });
        }
        let fbm = "sys/devices/platform/asus-nb-wmi/fan_boost_mode";
        if self.p(fbm).exists() {
            return Some(ProfileSource::FanBoostMode {
                rel_policy: fbm.to_string(),
            });
        }
        None
    }

    pub fn profile_path(&self) -> PathBuf {
        match self.profile_source() {
            Some(ProfileSource::AcpiPlatformProfile { rel_profile, .. })
            | Some(ProfileSource::PlatformProfileClass { rel_profile, .. }) => self.p(&rel_profile),
            Some(ProfileSource::ThrottleThermalPolicy { rel_policy })
            | Some(ProfileSource::FanBoostMode { rel_policy }) => self.p(&rel_policy),
            None => self.p("sys/firmware/acpi/platform_profile"),
        }
    }

    pub fn armoury_dir(&self) -> PathBuf {
        self.p("sys/class/firmware-attributes/asus-armoury/attributes")
    }

    pub fn nb_wmi_dir(&self) -> PathBuf {
        self.p("sys/devices/platform/asus-nb-wmi")
    }

    pub fn battery_dir(&self) -> Option<PathBuf> {
        let base = self.p("sys/class/power_supply");
        let mut entries: Vec<PathBuf> = fs::read_dir(&base)
            .ok()?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("BAT"))
                    .unwrap_or(false)
            })
            .collect();
        entries.sort();
        for d in &entries {
            let typ = read_trimmed(&d.join("type"));
            if typ.as_deref().map(|t| t == "Battery").unwrap_or(true)
                && ["energy_full", "charge_full", "capacity"]
                    .iter()
                    .any(|k| d.join(k).exists())
            {
                return Some(d.clone());
            }
        }
        entries.into_iter().next()
    }

    pub fn on_ac(&self) -> Option<bool> {
        let base = self.p("sys/class/power_supply");
        let mut entries: Vec<PathBuf> = fs::read_dir(&base)
            .ok()?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .collect();
        entries.sort();
        for d in entries {
            let typ = read_trimmed(&d.join("type"));
            if matches!(typ.as_deref(), Some("Mains" | "USB")) {
                if let Some(online) =
                    read_trimmed(&d.join("online")).and_then(|s| s.parse::<u8>().ok())
                {
                    if online == 1 {
                        return Some(true);
                    }
                }
            }
        }
        if let Some(bat) = self.battery_dir() {
            if let Some(st) = read_trimmed(&bat.join("status")) {
                return Some(!st.eq_ignore_ascii_case("Discharging"));
            }
        }
        None
    }

    pub fn kbd_dir(&self) -> PathBuf {
        let leds = self.p("sys/class/leds");
        let pref = leds.join("asus::kbd_backlight");
        if pref.join("brightness").exists() {
            return pref;
        }
        if let Ok(rd) = fs::read_dir(&leds) {
            let mut dirs: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
            dirs.sort();
            for d in dirs {
                if d.file_name()
                    .and_then(|s| s.to_str())
                    .map(|s| s.contains("kbd_backlight"))
                    .unwrap_or(false)
                    && d.join("brightness").exists()
                {
                    return d;
                }
            }
        }
        pref
    }

    pub fn canonical_kbd_rel(&self) -> String {
        let dir = self.kbd_dir();
        if let Ok(real) = fs::canonicalize(&dir) {
            if let Ok(base) = fs::canonicalize(&self.root) {
                if let Ok(rel) = real.strip_prefix(&base) {
                    if let Some(s) = rel.to_str() {
                        if s.starts_with("sys/devices/") {
                            return s.to_string();
                        }
                    }
                }
            }
        }
        let led_name = dir.file_name().unwrap_or_default().to_string_lossy();
        format!("sys/class/leds/{led_name}")
    }

    pub fn has_kbd_rgb_sysfs(&self) -> bool {
        self.kbd_dir().join("kbd_rgb_mode").exists()
    }

    /// Returns true when the current process can open `kbd_rgb_mode` directly for writing
    /// (for example via `99-asusius.rules` without needing `asusd` or `pkexec`).
    pub fn is_kbd_rgb_mode_writable(&self) -> bool {
        let p = self.kbd_dir().join("kbd_rgb_mode");
        p.exists() && fs::OpenOptions::new().write(true).open(&p).is_ok()
    }

    pub fn has_kbd_rgb_state_sysfs(&self) -> bool {
        self.kbd_dir().join("kbd_rgb_state").exists()
    }

    pub fn is_kbd_rgb_state_writable(&self) -> bool {
        let p = self.kbd_dir().join("kbd_rgb_state");
        p.exists() && fs::OpenOptions::new().write(true).open(&p).is_ok()
    }

    pub fn is_kbd_brightness_writable(&self) -> bool {
        let p = self.kbd_dir().join("brightness");
        p.exists() && fs::OpenOptions::new().write(true).open(&p).is_ok()
    }

    pub fn is_battery_threshold_writable(&self) -> bool {
        self.battery_dir()
            .map(|b| b.join("charge_control_end_threshold"))
            .is_some_and(|p| p.exists() && fs::OpenOptions::new().write(true).open(&p).is_ok())
    }

    pub fn discover_asus_hid_devices(&self) -> Vec<crate::hid::AsusHidDevice> {
        crate::hid::discover_asus_hid_devices(&self.root)
    }

    pub fn hid_aura_device(&self) -> Option<crate::hid::AsusHidDevice> {
        self.discover_asus_hid_devices()
            .into_iter()
            .find(|d| d.kind == crate::hid::AsusHidKind::Aura)
    }

    pub fn has_hid_aura(&self) -> bool {
        self.hid_aura_device().is_some()
    }

    pub fn is_hid_aura_writable(&self) -> bool {
        self.hid_aura_device().is_some_and(|d| d.writable)
    }

    pub fn set_kbd_effect_hid(
        &self,
        effect: &asusius_core::models::KbdEffect,
        save: bool,
    ) -> Result<()> {
        let dev = self.hid_aura_device().ok_or_else(|| {
            AsusiusError::BackendUnavailable("no ASUS USB HID Aura device found".into())
        })?;
        crate::hid::write_aura_effect(&dev, effect, save)
    }

    pub fn set_kbd_power_states_hid(
        &self,
        states: &[asusius_core::models::KbdPowerZoneState],
    ) -> Result<()> {
        let dev = self.hid_aura_device().ok_or_else(|| {
            AsusiusError::BackendUnavailable("no ASUS USB HID Aura device found".into())
        })?;
        crate::hid::write_aura_power_states(&dev, states)
    }

    pub fn set_kbd_brightness_hid(&self, level: u32) -> Result<()> {
        let dev = self.hid_aura_device().ok_or_else(|| {
            AsusiusError::BackendUnavailable("no ASUS USB HID Aura device found".into())
        })?;
        crate::hid::write_aura_brightness(&dev, level)
    }

    pub fn fan_curve_hwmon_path(&self) -> Option<(PathBuf, String)> {
        let plat_dir = self.p("sys/devices/platform");
        if let Ok(rd) = fs::read_dir(&plat_dir) {
            let mut drvs: Vec<String> = rd
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect();
            drvs.sort_by_key(|d| (d != "asus-nb-wmi", d.clone()));
            for drv in drvs {
                let hw_root = plat_dir.join(&drv).join("hwmon");
                let Ok(hrd) = fs::read_dir(&hw_root) else {
                    continue;
                };
                let mut hwmons: Vec<String> = hrd
                    .filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .filter(|n| {
                        n.strip_prefix("hwmon")
                            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                    })
                    .collect();
                hwmons.sort();
                for hw in hwmons {
                    let cand = hw_root.join(&hw);
                    if read_trimmed(&cand.join("name")).as_deref() == Some("asus_custom_fan_curve")
                    {
                        return Some((cand, format!("sys/devices/platform/{drv}/hwmon/{hw}")));
                    }
                }
            }
        }
        let hw = self.hwmon_by_name("asus_custom_fan_curve")?;
        if let (Ok(real), Ok(base)) = (fs::canonicalize(&hw), fs::canonicalize(&self.root)) {
            if let Ok(rel) = real.strip_prefix(&base) {
                if let Some(s) = rel.to_str() {
                    if s.starts_with("sys/devices/platform/")
                        || s.starts_with("sys/devices/virtual/hwmon/")
                        || s.starts_with("sys/class/hwmon/")
                    {
                        return Some((hw, s.to_string()));
                    }
                }
            }
        }
        let name = hw.file_name().unwrap_or_default().to_string_lossy();
        Some((hw.clone(), format!("sys/class/hwmon/{name}")))
    }

    pub fn hwmon_by_name(&self, want: &str) -> Option<PathBuf> {
        let base = self.p("sys/class/hwmon");
        if let Ok(rd) = fs::read_dir(base) {
            let mut dirs: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
            dirs.sort();
            if let Some(found) = dirs
                .into_iter()
                .find(|d| read_trimmed(&d.join("name")).as_deref() == Some(want))
            {
                return Some(found);
            }
        }
        let plat_dir = self.p("sys/devices/platform");
        if let Ok(rd) = fs::read_dir(&plat_dir) {
            let mut drvs: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
            drvs.sort();
            for drv in drvs {
                let hw_root = drv.join("hwmon");
                let Ok(hrd) = fs::read_dir(&hw_root) else {
                    continue;
                };
                let mut hwmons: Vec<PathBuf> =
                    hrd.filter_map(|e| e.ok().map(|x| x.path())).collect();
                hwmons.sort();
                if let Some(found) = hwmons
                    .into_iter()
                    .find(|d| read_trimmed(&d.join("name")).as_deref() == Some(want))
                {
                    return Some(found);
                }
            }
        }
        None
    }

    pub fn read_dmi_safe(&self) -> DmiInfo {
        DmiInfo {
            sys_vendor: self
                .read_str("sys/class/dmi/id/sys_vendor")
                .unwrap_or_default(),
            product_name: self
                .read_str("sys/class/dmi/id/product_name")
                .unwrap_or_default(),
            product_family: self
                .read_str("sys/class/dmi/id/product_family")
                .unwrap_or_default(),
            board_name: self
                .read_str("sys/class/dmi/id/board_name")
                .unwrap_or_default(),
            bios_version: self
                .read_str("sys/class/dmi/id/bios_version")
                .unwrap_or_default(),
        }
    }

    pub fn display_devices(&self) -> Vec<PciDisplayDevice> {
        let base = self.p("sys/bus/pci/devices");
        let mut addrs: Vec<String> = fs::read_dir(&base)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        addrs.sort();
        let mut out = Vec::new();
        for addr in addrs {
            let d = base.join(&addr);
            let cls = read_trimmed(&d.join("class")).unwrap_or_default();
            if !cls.starts_with("0x03") {
                continue;
            }
            let driver = fs::read_link(d.join("driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            out.push(PciDisplayDevice {
                addr,
                vendor: read_trimmed(&d.join("vendor")).unwrap_or_default(),
                device: read_trimmed(&d.join("device")).unwrap_or_default(),
                driver,
                boot_vga: read_trimmed(&d.join("boot_vga")),
                dir: d,
            });
        }
        out
    }

    /// Read PCI runtime PM state without waking the device.
    pub fn runtime_state(pci_dir: &Path) -> (Option<String>, Option<String>) {
        (
            read_trimmed(&pci_dir.join("power/runtime_status")),
            read_trimmed(&pci_dir.join("power_state")),
        )
    }

    pub fn probe(&self) -> BTreeMap<Capability, CapStatus> {
        let mut st = BTreeMap::new();
        st.insert(
            Capability::Profile,
            if self.profile_source().is_some() {
                CapStatus::ok()
            } else {
                CapStatus::unavailable("platform_profile not present")
            },
        );
        if !self.armoury_dir().is_dir() {
            let why = "asus-armoury firmware attributes not present (kernel/driver)";
            st.insert(Capability::PowerLimits, CapStatus::unavailable(why));
            let has_nb_attrs = self
                .get_attributes()
                .map(|attrs| !attrs.is_empty())
                .unwrap_or(false);
            st.insert(
                Capability::FirmwareAttributes,
                if has_nb_attrs {
                    CapStatus {
                        available: true,
                        reason: "asus-nb-wmi fallback attributes".into(),
                    }
                } else {
                    CapStatus::unavailable(why)
                },
            );
        } else {
            st.insert(Capability::FirmwareAttributes, CapStatus::ok());
            let limits = self.get_limits().unwrap_or_default();
            if limits.is_empty() {
                st.insert(
                    Capability::PowerLimits,
                    CapStatus::unavailable("no integer attributes exposed"),
                );
            } else if !limits.iter().any(|l| l.bounded()) {
                st.insert(
                    Capability::PowerLimits,
                    CapStatus::unavailable(
                        "attributes present but firmware exposes no readable values",
                    ),
                );
            } else {
                st.insert(Capability::PowerLimits, CapStatus::ok());
            }
        }
        let bat = self.battery_dir();
        let thr = bat
            .as_ref()
            .map(|b| b.join("charge_control_end_threshold").exists())
            .unwrap_or(false);
        st.insert(
            Capability::BatteryThreshold,
            if thr {
                CapStatus::ok()
            } else {
                CapStatus::unavailable("charge_control_end_threshold not present")
            },
        );
        let full = bat
            .as_ref()
            .map(|b| b.join("energy_full_design").exists() || b.join("charge_full_design").exists())
            .unwrap_or(false);
        st.insert(
            Capability::BatteryHealth,
            if full {
                CapStatus::ok()
            } else {
                CapStatus::unavailable("battery energy not present")
            },
        );
        let has_gpu_attr = self.armoury_dir().join("gpu_mux_mode").exists()
            || self.armoury_dir().join("dgpu_disable").exists()
            || self.nb_wmi_dir().join("gpu_mux_mode").exists()
            || self.nb_wmi_dir().join("dgpu_disable").exists();
        st.insert(
            Capability::GpuMode,
            if has_gpu_attr {
                CapStatus {
                    available: true,
                    reason: "inferred from mux/dgpu attributes".into(),
                }
            } else {
                CapStatus::unavailable("no gpu_mux_mode/dgpu_disable attribute")
            },
        );
        st.insert(
            Capability::KbdBrightness,
            if self.kbd_dir().join("brightness").exists() {
                CapStatus::ok()
            } else {
                CapStatus::unavailable("keyboard backlight not present")
            },
        );
        st.insert(
            Capability::KbdRgb,
            if self.has_kbd_rgb_sysfs() {
                CapStatus {
                    available: true,
                    reason: "TUF kbd_rgb_mode via asusius-helper (write-only)".into(),
                }
            } else if self.has_hid_aura() {
                CapStatus {
                    available: true,
                    reason: "ASUS USB HID Aura via hidraw".into(),
                }
            } else {
                CapStatus::unavailable("kbd_rgb_* not present; use optional asusd D-Bus")
            },
        );
        st.insert(
            Capability::FanCurves,
            if self.fan_curve_hwmon_path().is_some() {
                CapStatus::ok()
            } else {
                CapStatus::unavailable("asus_custom_fan_curve hwmon not present")
            },
        );
        st.insert(Capability::Telemetry, CapStatus::ok());
        st
    }

    pub fn profile_choices(&self) -> Vec<(Profile, String)> {
        let Some(src) = self.profile_source() else {
            return Vec::new();
        };
        let raw = match src {
            ProfileSource::AcpiPlatformProfile { rel_choices, .. }
            | ProfileSource::PlatformProfileClass { rel_choices, .. } => {
                read_trimmed(&self.p(&rel_choices)).unwrap_or_default()
            }
            ProfileSource::ThrottleThermalPolicy { .. } | ProfileSource::FanBoostMode { .. } => {
                return vec![
                    (Profile::Balanced, "0".to_string()),
                    (Profile::Performance, "1".to_string()),
                    (Profile::Quiet, "2".to_string()),
                ];
            }
        };
        let mut out = Vec::new();
        for tok in raw.split_whitespace() {
            if let Ok(p) = Profile::parse(tok) {
                if !out.iter().any(|(existing, _)| *existing == p) {
                    out.push((p, tok.to_string()));
                }
            }
        }
        out
    }

    pub fn profile_write_pair(&self, profile: Profile) -> Result<(String, String)> {
        let src = self.profile_source().ok_or_else(|| {
            AsusiusError::BackendUnavailable("platform_profile unavailable".into())
        })?;
        match src {
            ProfileSource::AcpiPlatformProfile { rel_profile, .. }
            | ProfileSource::PlatformProfileClass { rel_profile, .. } => {
                let choices = self.profile_choices();
                let raw = if choices.is_empty() {
                    profile.as_str().to_string()
                } else if let Some((_, tok)) = choices.iter().find(|(p, _)| *p == profile) {
                    tok.clone()
                } else {
                    return Err(AsusiusError::Validation(format!(
                        "profile {} not offered by firmware",
                        profile.as_str()
                    )));
                };
                Ok((format!("/{rel_profile}"), raw))
            }
            ProfileSource::ThrottleThermalPolicy { rel_policy }
            | ProfileSource::FanBoostMode { rel_policy } => Ok((
                format!("/{rel_policy}"),
                profile.throttle_policy_id().to_string(),
            )),
        }
    }

    pub fn get_profile(&self) -> Result<Profile> {
        let src = self.profile_source().ok_or_else(|| {
            AsusiusError::BackendUnavailable("platform_profile unreadable".into())
        })?;
        match src {
            ProfileSource::AcpiPlatformProfile { rel_profile, .. }
            | ProfileSource::PlatformProfileClass { rel_profile, .. } => {
                let raw = read_trimmed(&self.p(&rel_profile)).ok_or_else(|| {
                    AsusiusError::BackendUnavailable("platform_profile unreadable".into())
                })?;
                Profile::parse(&raw)
            }
            ProfileSource::ThrottleThermalPolicy { rel_policy } => {
                let id = read_i64(&self.p(&rel_policy)).ok_or_else(|| {
                    AsusiusError::BackendUnavailable("throttle_thermal_policy unreadable".into())
                })?;
                Profile::from_throttle_policy_id(id)
            }
            ProfileSource::FanBoostMode { rel_policy } => {
                let id = read_i64(&self.p(&rel_policy)).ok_or_else(|| {
                    AsusiusError::BackendUnavailable("fan_boost_mode unreadable".into())
                })?;
                Profile::from_throttle_policy_id(id)
            }
        }
    }

    pub fn set_profile(&self, profile: Profile) -> Result<()> {
        let (abs, val) = self.profile_write_pair(profile)?;
        self.write_sysfs(&abs, &val)
    }

    pub fn get_attributes(&self) -> Result<Vec<FirmwareAttribute>> {
        let dir = self.armoury_dir();
        let mut out = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        if dir.is_dir() {
            let mut subdirs: Vec<PathBuf> = fs::read_dir(&dir)?
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| p.is_dir())
                .collect();
            subdirs.sort();
            for d in subdirs {
                let Some(typ) = read_trimmed(&d.join("type")) else {
                    continue;
                };
                let name = d
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let cur_path = d.join("current_value");
                let cur_raw = read_trimmed(&cur_path);
                let current = match (typ.as_str(), cur_raw) {
                    ("integer", Some(s)) => s.parse::<i64>().ok().map(serde_json::Value::from),
                    (_, Some(s)) => Some(serde_json::Value::from(s)),
                    _ => None,
                };
                let poss = read_trimmed(&d.join("possible_values"))
                    .map(|raw| parse_possible_values_trimmed(&raw))
                    .unwrap_or_default();
                let writable = cur_path.exists()
                    && file_has_write_bits(&cur_path)
                    && !firmware_attr_read_only(&name);
                let requires_reboot = firmware_attr_requires_reboot(&name);
                seen.insert(name.clone());
                out.push(FirmwareAttribute {
                    name,
                    attr_type: typ,
                    current,
                    possible_values: poss,
                    display_name: read_trimmed(&d.join("display_name")).unwrap_or_default(),
                    writable,
                    requires_reboot,
                    source: "asus-armoury".into(),
                });
            }
        }
        let nb_dir = self.nb_wmi_dir();
        if nb_dir.is_dir() {
            for spec in NB_WMI_ATTR_SPECS {
                if seen.contains(spec.name) {
                    continue;
                }
                let leaf_path = nb_dir.join(spec.leaf);
                if !leaf_path.exists() {
                    continue;
                }
                let current = read_trimmed(&leaf_path).map(serde_json::Value::from);
                let poss = nb_wmi_possible_values(&nb_dir, spec);
                let writable = spec.writable
                    && file_has_write_bits(&leaf_path)
                    && !firmware_attr_read_only(spec.name);
                let requires_reboot = firmware_attr_requires_reboot(spec.name);
                seen.insert(spec.name.to_string());
                out.push(FirmwareAttribute {
                    name: spec.name.to_string(),
                    attr_type: "enumeration".into(),
                    current,
                    possible_values: poss,
                    display_name: spec.display_name.to_string(),
                    writable,
                    requires_reboot,
                    source: "asus-nb-wmi".into(),
                });
            }
        }
        if out.is_empty() && !dir.is_dir() {
            return Err(AsusiusError::BackendUnavailable(
                "asus-armoury not present".into(),
            ));
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn get_limits(&self) -> Result<Vec<PowerLimit>> {
        let dir = self.armoury_dir();
        if !dir.is_dir() {
            return Err(AsusiusError::BackendUnavailable(
                "asus-armoury not present".into(),
            ));
        }
        let mut subdirs: Vec<PathBuf> = fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.is_dir())
            .collect();
        subdirs.sort();
        let mut out = Vec::new();
        for d in subdirs {
            if read_trimmed(&d.join("type")).as_deref() != Some("integer")
                || !d.join("min_value").exists()
            {
                continue;
            }
            out.push(PowerLimit {
                name: d
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                current: read_i64(&d.join("current_value")),
                min: read_i64(&d.join("min_value")),
                max: read_i64(&d.join("max_value")),
                default: read_i64(&d.join("default_value")),
                increment: read_i64(&d.join("scalar_increment"))
                    .filter(|&v| v > 0)
                    .unwrap_or(1),
                display_name: read_trimmed(&d.join("display_name")).unwrap_or_default(),
            });
        }
        Ok(out)
    }

    pub fn set_limit(&self, name: &str, value: i64) -> Result<()> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(AsusiusError::Validation(format!(
                "bad attribute name {name:?}"
            )));
        }
        let lim = self
            .get_limits()?
            .into_iter()
            .find(|l| l.name == name)
            .ok_or_else(|| AsusiusError::Validation(format!("unknown power limit {name:?}")))?;
        lim.validate(value)?;
        let rel =
            format!("sys/class/firmware-attributes/asus-armoury/attributes/{name}/current_value");
        self.write_sysfs(&rel, &value.to_string())
    }

    fn validate_armoury_attr_value(&self, name: &str, value: i64) -> Result<String> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(AsusiusError::Validation(format!(
                "bad attribute name {name:?}"
            )));
        }
        if firmware_attr_read_only(name) {
            return Err(AsusiusError::Validation(format!(
                "{name}: attribute is read-only"
            )));
        }
        let dir = self.armoury_dir().join(name);
        if dir.is_dir() {
            let cur_path = dir.join("current_value");
            if !cur_path.exists() {
                return Err(AsusiusError::BackendUnavailable(format!(
                    "armoury attribute {name:?} has no current_value"
                )));
            }
            if !file_has_write_bits(&cur_path) {
                return Err(AsusiusError::Validation(format!(
                    "{name}: attribute is read-only"
                )));
            }
            match read_trimmed(&dir.join("type")).as_deref() {
                Some("integer") => {
                    if !dir.join("min_value").exists() || !dir.join("max_value").exists() {
                        return Err(AsusiusError::Validation(format!(
                            "{name}: firmware integer bounds missing"
                        )));
                    }
                    let lim = PowerLimit {
                        name: name.to_string(),
                        current: read_i64(&cur_path),
                        min: read_i64(&dir.join("min_value")),
                        max: read_i64(&dir.join("max_value")),
                        default: read_i64(&dir.join("default_value")),
                        increment: read_i64(&dir.join("scalar_increment"))
                            .filter(|&v| v > 0)
                            .unwrap_or(1),
                        display_name: read_trimmed(&dir.join("display_name")).unwrap_or_default(),
                    };
                    lim.validate(value)?;
                }
                Some("enumeration") => {
                    let poss = read_trimmed(&dir.join("possible_values")).unwrap_or_default();
                    let want = value.to_string();
                    if !parse_possible_values_trimmed(&poss)
                        .iter()
                        .any(|s| s == &want)
                    {
                        return Err(AsusiusError::Validation(format!(
                            "{name}: value {value} not in possible_values ({poss})"
                        )));
                    }
                }
                Some(other) => {
                    return Err(AsusiusError::Validation(format!(
                        "{name}: unsupported attribute type {other:?}"
                    )));
                }
                None => {
                    // Fall back to possible_values on minimal fixtures; fail closed otherwise.
                    let poss = read_trimmed(&dir.join("possible_values")).ok_or_else(|| {
                        AsusiusError::Validation(format!(
                            "{name}: attribute type and bounds unreadable"
                        ))
                    })?;
                    let want = value.to_string();
                    if !parse_possible_values_trimmed(&poss)
                        .iter()
                        .any(|s| s == &want)
                    {
                        return Err(AsusiusError::Validation(format!(
                            "{name}: value {value} not in possible_values ({poss})"
                        )));
                    }
                }
            }
            return Ok(format!(
                "sys/class/firmware-attributes/asus-armoury/attributes/{name}/current_value"
            ));
        }

        // Canonical asus-nb-wmi fallback for older kernels and Zenbook/Vivobook models.
        if let Some(spec) = find_nb_wmi_attr_spec(name) {
            let nb_dir = self.nb_wmi_dir();
            let leaf_path = nb_dir.join(spec.leaf);
            if leaf_path.exists() {
                if !spec.writable || !file_has_write_bits(&leaf_path) {
                    return Err(AsusiusError::Validation(format!(
                        "{name}: attribute is read-only"
                    )));
                }
                let poss = nb_wmi_possible_values(&nb_dir, spec);
                let want = value.to_string();
                if !poss.iter().any(|s| s == &want) {
                    return Err(AsusiusError::Validation(format!(
                        "{name}: value {value} not in possible_values ({})",
                        poss.join(";")
                    )));
                }
                return Ok(format!("sys/devices/platform/asus-nb-wmi/{}", spec.leaf));
            }
        }

        Err(AsusiusError::BackendUnavailable(format!(
            "armoury attribute {name:?} not present"
        )))
    }

    pub fn armoury_attr_write_pair(&self, name: &str, value: i64) -> Result<(String, String)> {
        let rel = self.validate_armoury_attr_value(name, value)?;
        let abs = if let (Ok(real), Ok(base)) =
            (fs::canonicalize(self.p(&rel)), fs::canonicalize(&self.root))
        {
            if let Ok(stripped) = real.strip_prefix(&base) {
                format!("/{}", stripped.to_string_lossy())
            } else {
                format!("/{rel}")
            }
        } else {
            format!("/{rel}")
        };
        Ok((abs, value.to_string()))
    }

    pub fn set_attribute(&self, name: &str, value: i64) -> Result<()> {
        let (abs, val) = self.armoury_attr_write_pair(name, value)?;
        self.write_sysfs(&abs, &val)
    }

    pub fn get_armoury_attr_i64(&self, name: &str) -> Option<i64> {
        if let Some(v) = read_i64(&self.armoury_dir().join(name).join("current_value")) {
            return Some(v);
        }
        let spec = find_nb_wmi_attr_spec(name)?;
        read_i64(&self.nb_wmi_dir().join(spec.leaf))
    }

    pub fn get_gpu_mux_mode(&self) -> Option<i64> {
        self.get_armoury_attr_i64("gpu_mux_mode")
    }

    pub fn get_dgpu_disable(&self) -> Option<i64> {
        self.get_armoury_attr_i64("dgpu_disable")
    }

    pub fn armoury_pending_reboot(&self) -> Option<bool> {
        read_i64(&self.p("sys/class/firmware-attributes/asus-armoury/attributes/pending_reboot"))
            .map(|v| v != 0)
    }

    /// Return whether firmware `/sys` exposes `gpu_mux_mode` or `dgpu_disable`.
    pub fn has_gpu_mode_control(&self) -> bool {
        self.get_gpu_mux_mode().is_some() || self.get_dgpu_disable().is_some()
    }

    /// Read GPU mode status directly from firmware `/sys` (`asus-armoury` / `asus-nb-wmi`).
    pub fn get_gpu_status(&self) -> Result<asusius_core::models::GpuStatus> {
        use asusius_core::models::{GpuAction, GpuBackend, GpuMode, GpuStatus};

        let mux = self.get_gpu_mux_mode();
        let dgpu_dis = self.get_dgpu_disable();
        if mux.is_none() && dgpu_dis.is_none() {
            return Err(AsusiusError::BackendUnavailable(
                "no firmware gpu_mux_mode or dgpu_disable sysfs attribute found".into(),
            ));
        }

        let mut supported = Vec::new();
        if dgpu_dis.is_some() {
            supported.push(GpuMode::Integrated);
        }
        supported.push(GpuMode::Hybrid);
        if mux.is_some() {
            supported.push(GpuMode::AsusMuxDgpu);
        }

        let mode = if mux == Some(0) {
            GpuMode::AsusMuxDgpu
        } else if dgpu_dis == Some(1) {
            GpuMode::Integrated
        } else {
            GpuMode::Hybrid
        };

        let pending_action = if self.armoury_pending_reboot() == Some(true) {
            Some(GpuAction::Reboot)
        } else {
            None
        };
        let dgpu_power = read_dgpu_runtime_power_under(&self.p("sys/bus/pci/devices"));

        Ok(GpuStatus {
            mode,
            supported,
            pending_mode: None,
            pending_action,
            dgpu_power,
            backend: GpuBackend::Sysfs,
        })
    }

    /// Build validated firmware `/sys` write pairs for a GPU mode transition.
    /// Rejects direct `AsusMuxDgpu <-> Integrated` switches so firmware/display state
    /// never combines a MUX change with `dgpu_disable` before a reboot.
    pub fn gpu_mode_write_pairs(
        &self,
        mode: asusius_core::models::GpuMode,
    ) -> Result<Vec<(String, String)>> {
        use asusius_core::models::GpuMode;

        let st = self.get_gpu_status()?;
        if !st.supported.contains(&mode) {
            return Err(AsusiusError::Validation(format!(
                "GPU mode '{}' is not supported by firmware /sys attributes",
                mode.as_str()
            )));
        }
        if st.mode == mode {
            return Ok(Vec::new());
        }
        if matches!(
            (st.mode, mode),
            (GpuMode::AsusMuxDgpu, GpuMode::Integrated)
                | (GpuMode::Integrated, GpuMode::AsusMuxDgpu)
        ) {
            return Err(AsusiusError::Validation(
                "Switching directly between Ultimate (MUX) and Integrated via firmware /sys is not allowed before a reboot. Switch to Hybrid first, restart, and then switch to the target mode.".into(),
            ));
        }

        let mut pairs = Vec::new();
        match mode {
            GpuMode::Integrated => {
                pairs.push(self.armoury_attr_write_pair("dgpu_disable", 1)?);
            }
            GpuMode::Hybrid => {
                if self.get_dgpu_disable() == Some(1) {
                    pairs.push(self.armoury_attr_write_pair("dgpu_disable", 0)?);
                }
                if self.get_gpu_mux_mode() == Some(0) {
                    pairs.push(self.armoury_attr_write_pair("gpu_mux_mode", 1)?);
                }
            }
            GpuMode::AsusMuxDgpu => {
                pairs.push(self.armoury_attr_write_pair("gpu_mux_mode", 0)?);
            }
            _ => {
                return Err(AsusiusError::Validation(format!(
                    "GPU mode '{}' is not supported by firmware /sys attributes",
                    mode.as_str()
                )));
            }
        }
        Ok(pairs)
    }

    /// Switch GPU mode directly via firmware `/sys` (`asus-armoury` / `asus-nb-wmi`).
    pub fn set_gpu_mode(
        &self,
        mode: asusius_core::models::GpuMode,
    ) -> Result<asusius_core::models::GpuAction> {
        use asusius_core::models::GpuAction;

        let pairs = self.gpu_mode_write_pairs(mode)?;
        if pairs.is_empty() {
            return Ok(GpuAction::Nothing);
        }
        for (abs, val) in pairs {
            self.write_sysfs(&abs, &val)?;
        }
        Ok(GpuAction::Reboot)
    }

    pub fn get_battery_threshold(&self) -> Result<i64> {
        let bat = self
            .battery_dir()
            .ok_or_else(|| AsusiusError::BackendUnavailable("no battery".into()))?;
        read_i64(&bat.join("charge_control_end_threshold")).ok_or_else(|| {
            AsusiusError::BackendUnavailable("charge_control_end_threshold unreadable".into())
        })
    }

    pub fn battery_threshold_write_pair(&self, percent: i64) -> Result<(String, String)> {
        validate_charge_limit(percent)?;
        let bat = self
            .battery_dir()
            .ok_or_else(|| AsusiusError::BackendUnavailable("no battery".into()))?;
        let name = bat.file_name().unwrap_or_default().to_string_lossy();
        Ok((
            format!("/sys/class/power_supply/{name}/charge_control_end_threshold"),
            percent.to_string(),
        ))
    }

    pub fn set_battery_threshold(&self, percent: i64) -> Result<()> {
        let (abs, val) = self.battery_threshold_write_pair(percent)?;
        self.write_sysfs(&abs, &val)
    }

    pub fn get_battery_health(&self) -> Result<BatteryHealth> {
        let bat = self
            .battery_dir()
            .ok_or_else(|| AsusiusError::BackendUnavailable("battery energy unreadable".into()))?;
        let cycle_count = read_i64(&bat.join("cycle_count"));
        if let (Some(f), Some(d)) = (
            read_i64(&bat.join("energy_full")),
            read_i64(&bat.join("energy_full_design")),
        ) {
            return Ok(BatteryHealth {
                energy_full_uwh: f,
                energy_full_design_uwh: d,
                capacity_unit: asusius_core::BatteryCapacityUnit::Wh,
                cycle_count,
            });
        }
        if let (Some(f), Some(d)) = (
            read_i64(&bat.join("charge_full")),
            read_i64(&bat.join("charge_full_design")),
        ) {
            return Ok(BatteryHealth {
                energy_full_uwh: f,
                energy_full_design_uwh: d,
                capacity_unit: asusius_core::BatteryCapacityUnit::Ah,
                cycle_count,
            });
        }
        Err(AsusiusError::BackendUnavailable(
            "battery energy/charge values mismatched or unreadable".into(),
        ))
    }

    pub fn read_battery_health_summary(&self) -> BatteryHealthSummary {
        let (capacity_pct, status, power_w) = self.read_battery_snapshot();
        let charge_limit = self.get_battery_threshold().ok();
        let bat = self.battery_dir();
        let voltage_v = bat
            .as_deref()
            .and_then(|b| read_i64(&b.join("voltage_now")))
            .map(|uv| (uv.unsigned_abs() as f64) / 1_000_000.0);
        match self.get_battery_health() {
            Ok(h) => {
                let full_val = h.full_value();
                let design_val = h.design_value();
                let energy_now_wh = if h.capacity_unit == asusius_core::BatteryCapacityUnit::Wh {
                    bat.as_deref()
                        .and_then(|b| read_i64(&b.join("energy_now")))
                        .filter(|&v| v >= 0)
                        .map(|uwh| (uwh as f64) / 1_000_000.0)
                        .or_else(|| capacity_pct.map(|pct| full_val * f64::from(pct) / 100.0))
                } else {
                    None
                };
                BatteryHealthSummary {
                    capacity_pct,
                    health_pct: h.health_percent().ok(),
                    wear_pct: h.wear_percent().ok(),
                    energy_full_wh: Some(full_val),
                    energy_full_design_wh: Some(design_val),
                    energy_now_wh,
                    capacity_unit: h.capacity_unit,
                    cycle_count: h.cycle_count,
                    voltage_v,
                    power_w,
                    status,
                    charge_limit,
                }
            }
            Err(_) => BatteryHealthSummary {
                capacity_pct,
                health_pct: None,
                wear_pct: None,
                energy_full_wh: None,
                energy_full_design_wh: None,
                energy_now_wh: None,
                capacity_unit: asusius_core::BatteryCapacityUnit::default(),
                cycle_count: bat
                    .as_deref()
                    .and_then(|b| read_i64(&b.join("cycle_count"))),
                voltage_v,
                power_w,
                status,
                charge_limit,
            },
        }
    }

    pub fn read_battery_snapshot(&self) -> (Option<u8>, Option<String>, Option<f64>) {
        let Some(bat) = self.battery_dir() else {
            return (None, None, None);
        };
        let pct = read_i64(&bat.join("capacity"))
            .filter(|&v| (0..=100).contains(&v))
            .map(|v| v as u8);
        let status = read_trimmed(&bat.join("status"));
        let power_uw = read_i64(&bat.join("power_now"));
        let watts = if let Some(pw) = power_uw {
            Some((pw.unsigned_abs() as f64) / 1_000_000.0)
        } else if let (Some(c_ua), Some(v_uv)) = (
            read_i64(&bat.join("current_now")),
            read_i64(&bat.join("voltage_now")),
        ) {
            Some(((c_ua.unsigned_abs() as f64) * (v_uv.unsigned_abs() as f64)) / 1e12)
        } else {
            None
        };
        (pct, status, watts)
    }

    pub fn get_kbd_brightness(&self) -> Result<(u32, u32)> {
        let dir = self.kbd_dir();
        let cur = read_i64(&dir.join("brightness")).ok_or_else(|| {
            AsusiusError::BackendUnavailable("keyboard brightness unreadable".into())
        })?;
        let max = read_i64(&dir.join("max_brightness")).unwrap_or(3).max(1);
        Ok((cur.max(0) as u32, max as u32))
    }

    pub fn kbd_brightness_write_pair(&self, level: u32) -> Result<(String, String)> {
        let dir = self.kbd_dir();
        if !dir.join("brightness").exists() {
            return Err(AsusiusError::BackendUnavailable(
                "keyboard backlight not present".into(),
            ));
        }
        let max = read_i64(&dir.join("max_brightness")).unwrap_or(3).max(1) as u32;
        if level > max {
            return Err(AsusiusError::Validation(format!(
                "keyboard brightness {level} exceeds max {max}"
            )));
        }
        let rel = self.canonical_kbd_rel();
        Ok((format!("/{rel}/brightness"), level.to_string()))
    }

    pub fn set_kbd_brightness(&self, level: u32) -> Result<()> {
        let (abs, val) = self.kbd_brightness_write_pair(level)?;
        self.write_sysfs(&abs, &val)
    }

    pub fn kbd_rgb_mode_write_pair(&self, value: &str) -> Result<(String, String)> {
        if !self.has_kbd_rgb_sysfs() {
            return Err(AsusiusError::BackendUnavailable(
                "kbd_rgb_mode not present".into(),
            ));
        }
        validate_space_uints_sysfs(value, 6, 255, "kbd_rgb_mode")?;
        let rel = self.canonical_kbd_rel();
        Ok((format!("/{rel}/kbd_rgb_mode"), value.to_string()))
    }

    pub fn kbd_rgb_state_write_pair(&self, value: &str) -> Result<(String, String)> {
        if !self.has_kbd_rgb_state_sysfs() {
            return Err(AsusiusError::BackendUnavailable(
                "kbd_rgb_state not present".into(),
            ));
        }
        validate_space_uints_sysfs(value, 5, 1, "kbd_rgb_state")?;
        let rel = self.canonical_kbd_rel();
        Ok((format!("/{rel}/kbd_rgb_state"), value.to_string()))
    }

    pub fn set_kbd_effect_sysfs(
        &self,
        effect: &asusius_core::models::KbdEffect,
        save: bool,
    ) -> Result<()> {
        let payload = effect.to_tuf_rgb_mode(save)?;
        let (abs, val) = self.kbd_rgb_mode_write_pair(&payload)?;
        self.write_sysfs(&abs, &val)
    }

    pub fn set_kbd_rgb_state_sysfs(&self, value: &str) -> Result<()> {
        let (abs, val) = self.kbd_rgb_state_write_pair(value)?;
        self.write_sysfs(&abs, &val)
    }

    pub fn available_cpu_epp(&self) -> Vec<String> {
        let Some(raw) =
            read_trimmed(&self.p(
                "sys/devices/system/cpu/cpufreq/policy0/energy_performance_available_preferences",
            ))
        else {
            return Vec::new();
        };
        raw.split_whitespace()
            .filter(|tok| KNOWN_EPP_CHOICES.contains(tok))
            .map(ToString::to_string)
            .collect()
    }

    pub fn cpu_tuning_state(&self) -> CpuTuningState {
        let epp = self.get_cpu_epp();
        let mut epp_choices = self.available_cpu_epp();
        if epp_choices.is_empty() && epp.is_some() {
            epp_choices = KNOWN_EPP_CHOICES.iter().map(|s| (*s).to_string()).collect();
        }
        CpuTuningState {
            turbo_boost: self.get_turbo_boost(),
            epp,
            epp_choices,
        }
    }

    pub fn turbo_boost_sysfs_pair(&self, enable: bool) -> Result<(String, String)> {
        let intel = "sys/devices/system/cpu/intel_pstate/no_turbo";
        if self.p(intel).exists() {
            return Ok((
                "/sys/devices/system/cpu/intel_pstate/no_turbo".into(),
                if enable { "0" } else { "1" }.into(),
            ));
        }
        let amd = "sys/devices/system/cpu/cpufreq/boost";
        if self.p(amd).exists() {
            return Ok((
                "/sys/devices/system/cpu/cpufreq/boost".into(),
                if enable { "1" } else { "0" }.into(),
            ));
        }
        Err(AsusiusError::BackendUnavailable(
            "turbo/boost control not exposed by kernel".into(),
        ))
    }

    pub fn cpu_epp_sysfs_pairs(&self, epp: &str) -> Result<Vec<(String, String)>> {
        if !KNOWN_EPP_CHOICES.contains(&epp) {
            return Err(AsusiusError::Validation(format!("unknown cpu_epp {epp:?}")));
        }
        let base = self.p("sys/devices/system/cpu/cpufreq");
        let mut policies: Vec<PathBuf> = fs::read_dir(&base)
            .map_err(|e| AsusiusError::BackendUnavailable(format!("cpufreq unavailable: {e}")))?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("policy"))
                    .unwrap_or(false)
            })
            .collect();
        policies.sort();
        let mut out = Vec::new();
        for pol in policies {
            let name = pol.file_name().unwrap_or_default().to_string_lossy();
            let rel =
                format!("sys/devices/system/cpu/cpufreq/{name}/energy_performance_preference");
            if self.p(&rel).exists() {
                out.push((
                    format!("/sys/devices/system/cpu/cpufreq/{name}/energy_performance_preference"),
                    epp.to_string(),
                ));
            }
        }
        if out.is_empty() {
            return Err(AsusiusError::BackendUnavailable(
                "energy_performance_preference not exposed".into(),
            ));
        }
        Ok(out)
    }

    pub fn get_cpu_epp(&self) -> Option<String> {
        read_trimmed(
            &self.p("sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference"),
        )
    }

    pub fn set_cpu_epp(&self, epp: &str) -> Result<()> {
        if !KNOWN_EPP_CHOICES.contains(&epp) {
            return Err(AsusiusError::Validation(format!("unknown cpu_epp {epp:?}")));
        }
        let avail = self.available_cpu_epp();
        if !avail.is_empty() && !avail.iter().any(|c| c == epp) {
            return Err(AsusiusError::Validation(format!(
                "cpu_epp {epp:?} not offered by firmware"
            )));
        }
        let base = self.p("sys/devices/system/cpu/cpufreq");
        let mut policies: Vec<PathBuf> = fs::read_dir(&base)
            .map_err(|e| AsusiusError::BackendUnavailable(format!("cpufreq unavailable: {e}")))?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("policy"))
                    .unwrap_or(false)
            })
            .collect();
        policies.sort();
        if policies.is_empty() {
            return Err(AsusiusError::BackendUnavailable(
                "no cpufreq policy directories".into(),
            ));
        }
        let mut wrote = false;
        for pol in policies {
            let name = pol.file_name().unwrap_or_default().to_string_lossy();
            let rel =
                format!("sys/devices/system/cpu/cpufreq/{name}/energy_performance_preference");
            if self.p(&rel).exists() {
                self.write_sysfs(&rel, epp)?;
                wrote = true;
            }
        }
        if !wrote {
            return Err(AsusiusError::BackendUnavailable(
                "energy_performance_preference not exposed".into(),
            ));
        }
        Ok(())
    }

    pub fn get_turbo_boost(&self) -> Option<bool> {
        if let Some(no_turbo) = read_i64(&self.p("sys/devices/system/cpu/intel_pstate/no_turbo")) {
            return Some(no_turbo == 0);
        }
        if let Some(boost) = read_i64(&self.p("sys/devices/system/cpu/cpufreq/boost")) {
            return Some(boost != 0);
        }
        None
    }

    pub fn set_turbo_boost(&self, enable: bool) -> Result<()> {
        let intel = "sys/devices/system/cpu/intel_pstate/no_turbo";
        if self.p(intel).exists() {
            return self.write_sysfs(intel, if enable { "0" } else { "1" });
        }
        let amd = "sys/devices/system/cpu/cpufreq/boost";
        if self.p(amd).exists() {
            return self.write_sysfs(amd, if enable { "1" } else { "0" });
        }
        Err(AsusiusError::BackendUnavailable(
            "turbo/boost control not exposed by kernel".into(),
        ))
    }

    pub fn get_fan_curves(&self) -> Result<Vec<FanCurve>> {
        let (hw, _) = self
            .fan_curve_hwmon_path()
            .ok_or_else(|| AsusiusError::BackendUnavailable("fan curves hwmon absent".into()))?;
        let mut out = Vec::new();
        for (ch, fan_name) in [(1, "cpu"), (2, "gpu"), (3, "mid")] {
            let enable_p = hw.join(format!("pwm{ch}_enable"));
            if !enable_p.exists() {
                continue;
            }
            let enabled = read_i64(&enable_p).unwrap_or(2) == 1;
            let mut pts = Vec::with_capacity(FanCurve::N_POINTS);
            for pt in 1..=FanCurve::N_POINTS {
                let t = read_i64(&hw.join(format!("pwm{ch}_auto_point{pt}_temp")));
                let p = read_i64(&hw.join(format!("pwm{ch}_auto_point{pt}_pwm")));
                if let (Some(temp), Some(pwm)) = (t, p) {
                    pts.push(FanPoint { temp, pwm });
                }
            }
            if pts.len() == FanCurve::N_POINTS {
                out.push(FanCurve {
                    fan: fan_name.into(),
                    points: pts,
                    enabled,
                });
            }
        }
        Ok(out)
    }

    pub fn fan_curve_write_pairs(&self, curve: &FanCurve) -> Result<Vec<(String, String)>> {
        curve.validate()?;
        let ch = match curve.fan.trim().to_ascii_lowercase().as_str() {
            "cpu" => 1,
            "gpu" => 2,
            "mid" => 3,
            other => {
                return Err(AsusiusError::Validation(format!(
                    "unknown fan channel {other:?} (expected cpu, gpu, or mid)"
                )));
            }
        };
        let (hw, rel) = self
            .fan_curve_hwmon_path()
            .ok_or_else(|| AsusiusError::BackendUnavailable("fan curves hwmon absent".into()))?;
        if !hw.join(format!("pwm{ch}_enable")).exists() {
            return Err(AsusiusError::BackendUnavailable(format!(
                "fan channel {} (pwm{ch}) not exposed by firmware",
                curve.fan
            )));
        }
        let mut pairs = Vec::with_capacity(FanCurve::N_POINTS * 2 + 1);
        for (idx, pt) in curve.points.iter().enumerate() {
            let n = idx + 1;
            let t_rel = format!("{rel}/pwm{ch}_auto_point{n}_temp");
            let p_rel = format!("{rel}/pwm{ch}_auto_point{n}_pwm");
            if !self.p(&t_rel).exists() || !self.p(&p_rel).exists() {
                return Err(AsusiusError::BackendUnavailable(format!(
                    "fan curve point {n} missing on pwm{ch}"
                )));
            }
            pairs.push((format!("/{t_rel}"), pt.temp.to_string()));
            pairs.push((format!("/{p_rel}"), pt.pwm.to_string()));
        }
        pairs.push((
            format!("/{rel}/pwm{ch}_enable"),
            if curve.enabled { "1" } else { "2" }.to_string(),
        ));
        Ok(pairs)
    }

    pub fn set_fan_curve(&self, curve: &FanCurve) -> Result<()> {
        let pairs = self.fan_curve_write_pairs(curve)?;
        for (abs, val) in pairs {
            self.write_sysfs(&abs, &val)?;
        }
        Ok(())
    }

    pub fn reset_fan_curves_write_pairs(&self) -> Result<Vec<(String, String)>> {
        let (hw, rel) = self
            .fan_curve_hwmon_path()
            .ok_or_else(|| AsusiusError::BackendUnavailable("fan curves hwmon absent".into()))?;
        let mut pairs = Vec::new();
        for ch in [1, 2, 3] {
            if hw.join(format!("pwm{ch}_enable")).exists() {
                pairs.push((format!("/{rel}/pwm{ch}_enable"), "2".to_string()));
            }
        }
        if pairs.is_empty() {
            return Err(AsusiusError::BackendUnavailable(
                "no fan curve channels exposed".into(),
            ));
        }
        Ok(pairs)
    }

    pub fn reset_fan_curves(&self) -> Result<()> {
        let pairs = self.reset_fan_curves_write_pairs()?;
        for (abs, val) in pairs {
            self.write_sysfs(&abs, &val)?;
        }
        Ok(())
    }

    pub fn read_cpu_temp_c(&self) -> Option<f64> {
        for name in ["coretemp", "k10temp", "zenpower", "asus"] {
            if let Some(hw) = self.hwmon_by_name(name) {
                let mut indices = Vec::new();
                if let Ok(rd) = fs::read_dir(&hw) {
                    for ent in rd.flatten() {
                        let fname = ent.file_name().to_string_lossy().into_owned();
                        if let Some(num) = fname
                            .strip_prefix("temp")
                            .and_then(|s| s.strip_suffix("_input"))
                            .and_then(|s| s.parse::<u32>().ok())
                        {
                            indices.push(num);
                        }
                    }
                }
                indices.sort_unstable();
                for &idx in &indices {
                    if let Some(lbl) = read_trimmed(&hw.join(format!("temp{idx}_label"))) {
                        let low = lbl.to_ascii_lowercase();
                        if low.contains("package id")
                            || low.contains("tdie")
                            || low.contains("tctl")
                            || low == "cpu"
                        {
                            if let Some(millideg) = read_i64(&hw.join(format!("temp{idx}_input"))) {
                                return Some(millideg as f64 / 1000.0);
                            }
                        }
                    }
                }
                if let Some(millideg) = read_i64(&hw.join("temp1_input")) {
                    return Some(millideg as f64 / 1000.0);
                }
            }
        }
        None
    }

    pub fn read_fan_rpms(&self) -> BTreeMap<String, u32> {
        let mut out = BTreeMap::new();
        let hw = [
            "asus",
            "asus_nb_wmi",
            "asus-ec-sensors",
            "thinkpad",
            "dell_smm",
            "acpi_fan",
        ]
        .into_iter()
        .find_map(|name| self.hwmon_by_name(name));
        let Some(hw) = hw else {
            return out;
        };
        let mut indices = Vec::new();
        if let Ok(rd) = fs::read_dir(&hw) {
            for ent in rd.flatten() {
                let fname = ent.file_name().to_string_lossy().into_owned();
                if let Some(num) = fname
                    .strip_prefix("fan")
                    .and_then(|s| s.strip_suffix("_input"))
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    indices.push(num);
                }
            }
        }
        indices.sort_unstable();
        for idx in indices {
            if let Some(rpm) = read_i64(&hw.join(format!("fan{idx}_input"))) {
                let label = read_trimmed(&hw.join(format!("fan{idx}_label")))
                    .unwrap_or_else(|| format!("fan{idx}"));
                out.insert(label, rpm.max(0) as u32);
            }
        }
        out
    }

    /// Role-mapped `(cpu_fan_rpm, gpu_fan_rpm, mid_fan_rpm, extras)` so CPU & GPU fans
    /// are never swapped by alphabetical `BTreeMap` ordering.
    #[allow(clippy::type_complexity)]
    pub fn read_fan_roles(
        &self,
    ) -> (
        Option<(String, u32)>,
        Option<(String, u32)>,
        Option<(String, u32)>,
    ) {
        let rpms = self.read_fan_rpms();
        let mut cpu = None;
        let mut gpu = None;
        let mut mid = None;
        let mut unlabelled = Vec::new();
        for (lbl, rpm) in rpms {
            let low = lbl.to_ascii_lowercase();
            if low.contains("cpu") && cpu.is_none() {
                cpu = Some((lbl, rpm));
            } else if low.contains("gpu") && gpu.is_none() {
                gpu = Some((lbl, rpm));
            } else if (low.contains("mid") || low.contains("sys") || low.contains("chassis"))
                && mid.is_none()
            {
                mid = Some((lbl, rpm));
            } else {
                unlabelled.push((lbl, rpm));
            }
        }
        for pair in unlabelled {
            if cpu.is_none() {
                cpu = Some(pair);
            } else if gpu.is_none() {
                gpu = Some(pair);
            } else if mid.is_none() {
                mid = Some(pair);
            }
        }
        (cpu, gpu, mid)
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BatteryHealthSummary {
    pub capacity_pct: Option<u8>,
    pub health_pct: Option<f64>,
    pub wear_pct: Option<f64>,
    pub energy_full_wh: Option<f64>,
    pub energy_full_design_wh: Option<f64>,
    #[serde(default)]
    pub energy_now_wh: Option<f64>,
    #[serde(default)]
    pub capacity_unit: asusius_core::BatteryCapacityUnit,
    pub cycle_count: Option<i64>,
    pub voltage_v: Option<f64>,
    pub power_w: Option<f64>,
    pub status: Option<String>,
    pub charge_limit: Option<i64>,
}

impl BatteryHealthSummary {
    pub fn full_energy_wh_if_wh(&self) -> Option<f64> {
        (self.capacity_unit == asusius_core::BatteryCapacityUnit::Wh)
            .then_some(self.energy_full_wh)
            .flatten()
    }

    pub fn current_energy_wh_if_wh(&self) -> Option<f64> {
        (self.capacity_unit == asusius_core::BatteryCapacityUnit::Wh)
            .then_some(self.energy_now_wh)
            .flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperBatchOutcome {
    pub written: Vec<String>,
    pub failed: Vec<(String, String)>,
    pub skipped: Vec<String>,
}

fn extract_bracket_field<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let pos = text.find(prefix)?;
    let rest = &text[pos + prefix.len()..];
    let end = rest.find(']')?;
    Some(&rest[..end])
}

pub fn parse_helper_batch_error(stderr: &str) -> Option<HelperBatchOutcome> {
    let w_raw = extract_bracket_field(stderr, "written=[")?;
    let f_raw = extract_bracket_field(stderr, "failed=[")?;
    let s_raw = extract_bracket_field(stderr, "skipped=[")?;

    let split_list = |s: &str| -> Vec<String> {
        s.split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(ToString::to_string)
            .collect()
    };

    let written = split_list(w_raw);
    let skipped = split_list(s_raw);
    let failed = split_list(f_raw)
        .into_iter()
        .map(|entry| {
            if let Some((p, err)) = entry.split_once('=') {
                (p.trim().to_string(), err.trim().to_string())
            } else {
                (entry, "write failed".to_string())
            }
        })
        .collect();

    Some(HelperBatchOutcome {
        written,
        failed,
        skipped,
    })
}

pub fn format_partial_helper_error(stderr: &str) -> String {
    let trimmed = stderr.trim();
    let Some(out) = parse_helper_batch_error(trimmed) else {
        return trimmed.to_string();
    };
    let mut parts = Vec::new();
    if !out.written.is_empty() {
        parts.push(format!("changed: {}", out.written.join(", ")));
    }
    if !out.failed.is_empty() {
        let f: Vec<String> = out
            .failed
            .iter()
            .map(|(p, e)| format!("{p} ({e})"))
            .collect();
        parts.push(format!("failed: {}", f.join(", ")));
    }
    if !out.skipped.is_empty() {
        parts.push(format!("unapplied: {}", out.skipped.join(", ")));
    }
    let heading = if out.written.is_empty() {
        "Hardware update failed"
    } else {
        "Partial hardware update"
    };
    format!("{heading}: {}", parts.join("; "))
}

/// Standard distribution installation locations for the privileged `asusius-helper` binary.
pub const HELPER_CANDIDATE_PATHS: &[&str] = &[
    "/usr/local/libexec/asusius-helper",
    "/usr/libexec/asusius-helper",
    "/usr/lib/asusius/asusius-helper",
];

/// Pure, testable helper path resolver parameterized by overrides and executable location.
pub fn resolve_helper_bin_in(
    explicit: Option<&Path>,
    env_override: Option<&str>,
    compile_time_override: Option<&str>,
    exe_path: Option<&Path>,
    candidates: &[&str],
) -> PathBuf {
    if let Some(p) = explicit {
        if !p.as_os_str().is_empty() {
            return p.to_path_buf();
        }
    }
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(raw) = compile_time_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && Path::new(trimmed).exists() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(exe) = exe_path {
        if let Some(grandparent) = exe.parent().and_then(|p| p.parent()) {
            let sibling = grandparent.join("libexec").join("asusius-helper");
            if sibling.exists() {
                return sibling;
            }
        }
    }
    for candidate in candidates {
        let p = Path::new(candidate);
        if p.exists() {
            return p.to_path_buf();
        }
    }
    if let Some(raw) = compile_time_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from("/usr/libexec/asusius-helper")
}

/// Resolve the `asusius-helper` binary location from explicit path, runtime env,
/// compile-time packaging path (`ASUSIUS_HELPER_BIN`), sibling `../libexec`, or distro candidates.
pub fn resolve_helper_bin(explicit: Option<&Path>) -> PathBuf {
    let env_val = std::env::var("ASUSIUS_HELPER_BIN").ok();
    let exe = std::env::current_exe().ok();
    resolve_helper_bin_in(
        explicit,
        env_val.as_deref(),
        option_env!("ASUSIUS_HELPER_BIN"),
        exe.as_deref(),
        HELPER_CANDIDATE_PATHS,
    )
}

fn is_executable_file_busy(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::ExecutableFileBusy || err.raw_os_error() == Some(26)
}

/// Asynchronous pkexec + `asusius-helper` sysfs batch writer (never blocks the UI thread).
pub async fn write_via_helper_async(
    pairs: &[(String, String)],
    helper_bin: Option<&Path>,
    use_pkexec: bool,
) -> Result<()> {
    if pairs.is_empty() {
        return Err(AsusiusError::Validation(
            "helper write requires at least one path/value pair".into(),
        ));
    }
    if pairs.len() > 64 {
        return Err(AsusiusError::Validation(
            "helper write exceeds 64-pair limit".into(),
        ));
    }
    for (p, v) in pairs {
        if !p.starts_with("/sys/") || p.contains('\0') || p.chars().any(char::is_control) {
            return Err(AsusiusError::Validation(format!(
                "invalid helper sysfs path {p:?}"
            )));
        }
        if v.is_empty() || v.len() > 64 || v.contains('\0') || v.chars().any(char::is_control) {
            return Err(AsusiusError::Validation(format!(
                "invalid helper value for {p:?}"
            )));
        }
    }
    let bin = resolve_helper_bin(helper_bin);
    let mut last_err = None;
    let mut out_opt = None;
    for attempt in 0..5 {
        let mut cmd = if use_pkexec {
            let mut c = tokio::process::Command::new("pkexec");
            c.arg(&bin);
            c
        } else {
            tokio::process::Command::new(&bin)
        };
        if pairs.len() == 1 {
            cmd.arg("write").arg(&pairs[0].0).arg(&pairs[0].1);
        } else {
            cmd.arg("write-batch");
            for (p, v) in pairs {
                cmd.arg(p).arg(v);
            }
        }
        cmd.stdin(std::process::Stdio::null());
        match cmd.output().await {
            Ok(out) => {
                out_opt = Some(out);
                break;
            }
            Err(e) if is_executable_file_busy(&e) && attempt < 4 => {
                last_err = Some(e);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }
    let out = match out_opt {
        Some(out) => out,
        None => {
            let e = last_err.expect("retry loop records error before exiting without output");
            return Err(AsusiusError::Backend(format!(
                "failed to invoke helper: {e}"
            )));
        }
    };
    if out.status.success() {
        Ok(())
    } else {
        let code = out.status.code().unwrap_or(-1);
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if code == 126 || code == 127 {
            Err(AsusiusError::PrivilegeRequired(if msg.is_empty() {
                "polkit authentication dismissed or pkexec unavailable".into()
            } else {
                msg
            }))
        } else {
            Err(AsusiusError::Backend(if msg.is_empty() {
                format!("helper exited with status {code}")
            } else {
                format_partial_helper_error(&msg)
            }))
        }
    }
}

pub fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn read_i64(path: &Path) -> Option<i64> {
    read_trimmed(path)?.parse::<i64>().ok()
}

/// Populate an isolated FX608JHR-like sysfs fixture tree for `ASUSIUS_FAKE_WORLD` / interactive QA.
pub fn populate_fake_world_root(root: &Path) -> Result<()> {
    let write_rel = |rel: &str, body: &str| -> Result<()> {
        let path = root.join(rel.trim_start_matches('/'));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, body)?;
        Ok(())
    };
    write_rel("sys/firmware/acpi/platform_profile", "balanced\n")?;
    write_rel(
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance\n",
    )?;
    write_rel("sys/class/power_supply/BAT0/type", "Battery\n")?;
    write_rel("sys/class/power_supply/BAT0/capacity", "82\n")?;
    write_rel("sys/class/power_supply/BAT0/status", "Charging\n")?;
    write_rel("sys/class/power_supply/BAT0/energy_full", "75600000\n")?;
    write_rel(
        "sys/class/power_supply/BAT0/energy_full_design",
        "90000000\n",
    )?;
    write_rel(
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "80\n",
    )?;
    write_rel("sys/class/power_supply/BAT0/voltage_now", "15600000\n")?;
    write_rel("sys/class/power_supply/BAT0/power_now", "11500000\n")?;
    write_rel("sys/class/power_supply/BAT0/cycle_count", "42\n")?;
    write_rel("sys/class/power_supply/AC0/type", "Mains\n")?;
    write_rel("sys/class/power_supply/AC0/online", "1\n")?;
    write_rel("sys/class/leds/asus::kbd_backlight/brightness", "3\n")?;
    write_rel("sys/class/leds/asus::kbd_backlight/max_brightness", "3\n")?;
    write_rel(
        "sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
        "1 0 158 42 71 1\n",
    )?;
    write_rel(
        "sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
        "1 1 1 0 1\n",
    )?;
    write_rel("sys/class/dmi/id/sys_vendor", "ASUSTeK COMPUTER INC.\n")?;
    write_rel("sys/class/dmi/id/product_name", "ASUS TUF Gaming F16\n")?;
    write_rel("sys/class/dmi/id/board_name", "FX608JHR\n")?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/panel_overdrive/type",
        "enumeration\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/panel_overdrive/current_value",
        "1\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/panel_overdrive/possible_values",
        "0;1\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/type",
        "enumeration\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value",
        "1\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/possible_values",
        "0;1\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/dgpu_disable/type",
        "enumeration\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/dgpu_disable/current_value",
        "0\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/dgpu_disable/possible_values",
        "0;1\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/charge_mode/type",
        "enumeration\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/charge_mode/current_value",
        "1\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/charge_mode/possible_values",
        "0;1;2\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/screen_auto_brightness/type",
        "enumeration\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/screen_auto_brightness/current_value",
        "0\n",
    )?;
    write_rel(
        "sys/class/firmware-attributes/asus-armoury/attributes/screen_auto_brightness/possible_values",
        "0;1\n",
    )?;
    write_rel("sys/devices/system/cpu/intel_pstate/no_turbo", "0\n")?;
    write_rel(
        "sys/devices/system/cpu/cpufreq/policy0/energy_performance_available_preferences",
        "default performance balance_performance balance_power power\n",
    )?;
    write_rel(
        "sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference",
        "balance_performance\n",
    )?;
    write_rel("sys/class/hwmon/hwmon0/name", "asus_custom_fan_curve\n")?;
    let temps = [35, 45, 55, 65, 75, 85, 92, 98];
    let pwms = [20, 40, 75, 115, 155, 195, 230, 255];
    for ch in [1u8, 2] {
        write_rel(&format!("sys/class/hwmon/hwmon0/pwm{ch}_enable"), "2\n")?;
        for (i, (&t, &p)) in temps.iter().zip(pwms.iter()).enumerate() {
            let pt = i + 1;
            write_rel(
                &format!("sys/class/hwmon/hwmon0/pwm{ch}_auto_point{pt}_temp"),
                &format!("{t}\n"),
            )?;
            write_rel(
                &format!("sys/class/hwmon/hwmon0/pwm{ch}_auto_point{pt}_pwm"),
                &format!("{p}\n"),
            )?;
        }
    }
    write_rel("sys/bus/pci/devices/0000:01:00.0/class", "0x030000\n")?;
    write_rel("sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n")?;
    write_rel("sys/bus/pci/devices/0000:01:00.0/device", "0x2d18\n")?;
    write_rel(
        "sys/bus/pci/devices/0000:01:00.0/uevent",
        "PCI_SLOT_NAME=0000:01:00.0\n",
    )?;
    write_rel(
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "suspended\n",
    )?;
    Ok(())
}

/// Read the discrete NVIDIA GPU runtime PM status without waking a D3cold device.
/// Filters by PCI display class (`0x03xxxx`) so sibling audio/USB-C functions are ignored.
pub fn read_dgpu_runtime_power_under(pci_devices_dir: &Path) -> Option<String> {
    let entries = fs::read_dir(pci_devices_dir).ok()?;
    let mut devs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    devs.sort();
    for dev in devs {
        let Ok(vendor) = fs::read_to_string(dev.join("vendor")) else {
            continue;
        };
        if !vendor.trim().eq_ignore_ascii_case("0x10de") {
            continue;
        }
        let Ok(class) = fs::read_to_string(dev.join("class")) else {
            continue;
        };
        let class = class.trim();
        if class.len() < 4 || !class[..4].eq_ignore_ascii_case("0x03") {
            continue;
        }
        if let Ok(rt) = fs::read_to_string(dev.join("power/runtime_status")) {
            let s = rt.trim();
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
        if let Ok(ps) = fs::read_to_string(dev.join("power_state")) {
            let s = ps.trim();
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_file_busy_classifier_matches_etxtbsy_only() {
        let by_kind = std::io::Error::new(std::io::ErrorKind::ExecutableFileBusy, "busy");
        assert!(is_executable_file_busy(&by_kind));
        let by_errno = std::io::Error::from_raw_os_error(26);
        assert!(is_executable_file_busy(&by_errno));
        assert!(!is_executable_file_busy(&std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing"
        )));
        assert!(!is_executable_file_busy(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied"
        )));
    }
}
