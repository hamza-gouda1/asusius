// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{fstat, openat, statat, AtFlags, FileType, Mode, OFlags};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MAX_BATCH: usize = 64;
const MAX_VALUE_LEN: usize = 64;
const MAX_SIBLING_BYTES: usize = 4096;

const PROFILES: &[&str] = &[
    "low-power",
    "quiet",
    "cool",
    "balanced",
    "balanced-performance",
    "performance",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperError {
    Rejected(String),
    WriteFailed(String),
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(msg) => write!(f, "rejected: {msg}"),
            Self::WriteFailed(msg) => write!(f, "write failed: {msg}"),
        }
    }
}

impl std::error::Error for HelperError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleKind {
    Profile,
    PlatformProfileClass,
    ThrottleThermalPolicy,
    FanBoostMode,
    NbWmiAttr,
    Armoury,
    Battery,
    KbdBrightness,
    KbdRgbMode,
    KbdRgbState,
    Fan,
    CpuTurbo,
    CpuEpp,
}

fn is_valid_value_chars(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_VALUE_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b' ' | b';'))
}

fn parse_ascii_uint(value: &str, lo: u64, hi: u64, what: &str) -> Result<u64, HelperError> {
    if value.is_empty()
        || value.len() > 10
        || !value.bytes().all(|b| b.is_ascii_digit())
        || (value.len() > 1 && value.starts_with('0'))
    {
        return Err(HelperError::Rejected(format!(
            "{what}: not a canonical non-negative integer"
        )));
    }
    let n: u64 = value
        .parse()
        .map_err(|_| HelperError::Rejected(format!("{what}: not a non-negative integer")))?;
    if n < lo || n > hi {
        return Err(HelperError::Rejected(format!(
            "{what}: {n} outside {lo}-{hi}"
        )));
    }
    Ok(n)
}

fn parse_signed_bounds(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits = trimmed.strip_prefix('-').unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse().ok()
}

/// Purely lexical POSIX path normalization (no filesystem access).
fn lexical_normalize_rel(abs_path: &str) -> Option<String> {
    if !abs_path.starts_with('/') || abs_path.as_bytes().contains(&0) {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in abs_path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

fn is_armoury_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

fn is_bat_dir(s: &str) -> bool {
    s.starts_with("BAT")
        && s.len() > 3
        && s[3..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_led_name(s: &str) -> bool {
    s.contains("kbd_backlight")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-'))
}

fn is_platform_drv(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_hwmon_dir(s: &str) -> bool {
    s.starts_with("hwmon") && s.len() > 5 && s[5..].bytes().all(|b| b.is_ascii_digit())
}

fn is_platform_profile_dir(s: &str) -> bool {
    const PREFIX: &str = "platform-profile-";
    s.starts_with(PREFIX)
        && s.len() > PREFIX.len()
        && s[PREFIX.len()..].bytes().all(|b| b.is_ascii_digit())
}

fn is_policy_dir(s: &str) -> bool {
    s.starts_with("policy") && s.len() > 6 && s[6..].bytes().all(|b| b.is_ascii_digit())
}

fn is_fan_leaf(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("pwm") else {
        return false;
    };
    let Some(channel) = rest.as_bytes().first().copied() else {
        return false;
    };
    if !matches!(channel, b'1'..=b'3') {
        return false;
    }
    let tail = &rest[1..];
    if tail == "_enable" {
        return true;
    }
    let Some(ap) = tail.strip_prefix("_auto_point") else {
        return false;
    };
    let Some(idx) = ap.as_bytes().first().copied() else {
        return false;
    };
    if !matches!(idx, b'1'..=b'8') {
        return false;
    }
    let suffix = &ap[1..];
    suffix == "_temp" || suffix == "_pwm"
}

fn is_asus_platform_drv(s: &str) -> bool {
    is_platform_drv(s) && s.to_ascii_lowercase().starts_with("asus")
}

fn match_rule(rel: &str) -> Option<RuleKind> {
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.as_slice() {
        ["sys", "firmware", "acpi", "platform_profile"] => Some(RuleKind::Profile),
        ["sys", "devices", "platform", drv, "platform-profile", prof, "profile"]
            if is_asus_platform_drv(drv) && is_platform_profile_dir(prof) =>
        {
            Some(RuleKind::PlatformProfileClass)
        }
        ["sys", "devices", "platform", "asus-nb-wmi", "throttle_thermal_policy"] => {
            Some(RuleKind::ThrottleThermalPolicy)
        }
        ["sys", "devices", "platform", "asus-nb-wmi", "fan_boost_mode"] => {
            Some(RuleKind::FanBoostMode)
        }
        ["sys", "devices", "platform", "asus-nb-wmi", "panel_od" | "boot_sound" | "mcu_powersave" | "mini_led_mode" | "dgpu_disable"
        | "gpu_mux_mode" | "egpu_enable" | "als_enable" | "lid_resume"] => {
            Some(RuleKind::NbWmiAttr)
        }
        ["sys", "class", "firmware-attributes", "asus-armoury", "attributes", attr, "current_value"]
        | ["sys", "devices", "virtual", "firmware-attributes", "asus-armoury", "attributes", attr, "current_value"]
            if is_armoury_name(attr) =>
        {
            Some(RuleKind::Armoury)
        }
        ["sys", "class", "power_supply", bat, "charge_control_end_threshold"]
            if is_bat_dir(bat) =>
        {
            Some(RuleKind::Battery)
        }
        ["sys", "devices", .., "power_supply", bat, "charge_control_end_threshold"]
            if is_bat_dir(bat) =>
        {
            Some(RuleKind::Battery)
        }
        ["sys", "class", "leds", led, "brightness"] if is_led_name(led) => {
            Some(RuleKind::KbdBrightness)
        }
        ["sys", "class", "leds", led, "kbd_rgb_mode"] if is_led_name(led) => {
            Some(RuleKind::KbdRgbMode)
        }
        ["sys", "class", "leds", led, "kbd_rgb_state"] if is_led_name(led) => {
            Some(RuleKind::KbdRgbState)
        }
        ["sys", "devices", "platform", drv, "leds", led, "brightness"]
            if is_platform_drv(drv) && is_led_name(led) =>
        {
            Some(RuleKind::KbdBrightness)
        }
        ["sys", "devices", "platform", drv, "leds", led, "kbd_rgb_mode"]
            if is_platform_drv(drv) && is_led_name(led) =>
        {
            Some(RuleKind::KbdRgbMode)
        }
        ["sys", "devices", "platform", drv, "leds", led, "kbd_rgb_state"]
            if is_platform_drv(drv) && is_led_name(led) =>
        {
            Some(RuleKind::KbdRgbState)
        }
        ["sys", "devices", .., "leds", led, "brightness"] if is_led_name(led) => {
            Some(RuleKind::KbdBrightness)
        }
        ["sys", "devices", .., "leds", led, "kbd_rgb_mode"] if is_led_name(led) => {
            Some(RuleKind::KbdRgbMode)
        }
        ["sys", "devices", .., "leds", led, "kbd_rgb_state"] if is_led_name(led) => {
            Some(RuleKind::KbdRgbState)
        }
        ["sys", "devices", "virtual", "hwmon", hwmon, leaf]
            if is_hwmon_dir(hwmon) && is_fan_leaf(leaf) =>
        {
            Some(RuleKind::Fan)
        }
        ["sys", "devices", "platform", drv, "hwmon", hwmon, leaf]
            if is_platform_drv(drv) && is_hwmon_dir(hwmon) && is_fan_leaf(leaf) =>
        {
            Some(RuleKind::Fan)
        }
        ["sys", "class", "hwmon", hwmon, leaf] if is_hwmon_dir(hwmon) && is_fan_leaf(leaf) => {
            Some(RuleKind::Fan)
        }
        ["sys", "devices", "system", "cpu", "intel_pstate", "no_turbo"]
        | ["sys", "devices", "system", "cpu", "cpufreq", "boost"] => Some(RuleKind::CpuTurbo),
        ["sys", "devices", "system", "cpu", "cpufreq", pol, "energy_performance_preference"]
            if is_policy_dir(pol) =>
        {
            Some(RuleKind::CpuEpp)
        }
        _ => None,
    }
}

/// Walk parent directory of a canonical absolute path using `O_PATH | O_DIRECTORY | O_NOFOLLOW`.
fn open_parent_dirfd(real_path: &Path) -> Result<OwnedFd, HelperError> {
    let parent_path = real_path
        .parent()
        .ok_or_else(|| HelperError::Rejected("no such attribute".into()))?;
    let dir_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut cur = openat(rustix::fs::CWD, "/", dir_flags, Mode::empty())
        .map_err(|e| HelperError::WriteFailed(format!("open root failed: {e}")))?;

    for comp in parent_path.components() {
        match comp {
            Component::RootDir => {}
            Component::Normal(seg) => {
                let next = openat(&cur, seg, dir_flags, Mode::empty())
                    .map_err(|_| HelperError::Rejected("no such attribute".into()))?;
                cur = next;
            }
            _ => {
                return Err(HelperError::Rejected("invalid canonical path".into()));
            }
        }
    }
    Ok(cur)
}

fn read_sibling(parent_fd: impl AsFd, name: &str) -> Option<String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let fd = openat(parent_fd, name, flags, Mode::empty()).ok()?;
    let st = fstat(&fd).ok()?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return None;
    }
    let mut file = File::from(fd);
    let mut buf = [0u8; MAX_SIBLING_BYTES + 1];
    let n = file.read(&mut buf).ok()?;
    if n > MAX_SIBLING_BYTES {
        return None;
    }
    let text = std::str::from_utf8(&buf[..n]).ok()?;
    Some(text.trim().to_string())
}

fn validate_by_rule(
    rule: RuleKind,
    parent_fd: impl AsFd,
    leaf: &str,
    value: &str,
) -> Result<(), HelperError> {
    match rule {
        RuleKind::Profile => {
            if !PROFILES.contains(&value) {
                return Err(HelperError::Rejected("unknown platform profile".into()));
            }
            if let Some(choices) = read_sibling(parent_fd, "platform_profile_choices") {
                if !choices.split_whitespace().any(|c| c == value) {
                    return Err(HelperError::Rejected(
                        "profile not offered by firmware".into(),
                    ));
                }
            }
            Ok(())
        }
        RuleKind::PlatformProfileClass => {
            if !PROFILES.contains(&value) {
                return Err(HelperError::Rejected("unknown platform profile".into()));
            }
            if let Some(name) = read_sibling(&parent_fd, "name") {
                if !name.to_ascii_lowercase().starts_with("asus") {
                    return Err(HelperError::Rejected(
                        "not an ASUS platform-profile driver".into(),
                    ));
                }
            }
            let choices = read_sibling(parent_fd, "choices").ok_or_else(|| {
                HelperError::Rejected("platform-profile choices unreadable".into())
            })?;
            if !choices.split_whitespace().any(|c| c == value) {
                return Err(HelperError::Rejected(
                    "profile not offered by firmware".into(),
                ));
            }
            Ok(())
        }
        RuleKind::ThrottleThermalPolicy => {
            if !matches!(value, "0" | "1" | "2") {
                return Err(HelperError::Rejected(
                    "throttle_thermal_policy must be 0, 1, or 2".into(),
                ));
            }
            Ok(())
        }
        RuleKind::FanBoostMode => {
            if !matches!(value, "0" | "1" | "2") {
                return Err(HelperError::Rejected(
                    "fan_boost_mode must be 0, 1, or 2".into(),
                ));
            }
            Ok(())
        }
        RuleKind::NbWmiAttr => match leaf {
            "panel_od" | "boot_sound" | "mcu_powersave" | "dgpu_disable" | "gpu_mux_mode"
            | "egpu_enable" | "als_enable" | "lid_resume" => {
                if !matches!(value, "0" | "1") {
                    return Err(HelperError::Rejected(format!("{leaf} must be 0 or 1")));
                }
                Ok(())
            }
            "mini_led_mode" => {
                if !matches!(value, "0" | "1" | "2") {
                    return Err(HelperError::Rejected(
                        "mini_led_mode must be 0, 1, or 2".into(),
                    ));
                }
                if let Some(avail) = read_sibling(parent_fd, "available_mini_led_mode") {
                    let allowed: Vec<&str> = avail
                        .split(|c: char| c == ';' || c.is_ascii_whitespace())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !allowed.is_empty() && !allowed.contains(&value) {
                        return Err(HelperError::Rejected(
                            "mini_led_mode value not in available_mini_led_mode".into(),
                        ));
                    }
                }
                Ok(())
            }
            _ => Err(HelperError::Rejected(
                "asus-nb-wmi leaf is not on the allow-list".into(),
            )),
        },
        RuleKind::Armoury => {
            let typ = read_sibling(&parent_fd, "type");
            match typ.as_deref() {
                Some("integer") => {
                    let lo_raw = read_sibling(&parent_fd, "min_value").ok_or_else(|| {
                        HelperError::Rejected("firmware bounds unreadable".into())
                    })?;
                    let hi_raw = read_sibling(&parent_fd, "max_value").ok_or_else(|| {
                        HelperError::Rejected("firmware bounds unreadable".into())
                    })?;
                    let lo = parse_signed_bounds(&lo_raw).ok_or_else(|| {
                        HelperError::Rejected("firmware bounds unreadable".into())
                    })?;
                    let hi = parse_signed_bounds(&hi_raw).ok_or_else(|| {
                        HelperError::Rejected("firmware bounds unreadable".into())
                    })?;
                    if lo < 0 || hi < lo {
                        return Err(HelperError::Rejected(
                            "firmware reports no usable bounds".into(),
                        ));
                    }
                    let n = parse_ascii_uint(value, lo as u64, hi as u64, "value")?;
                    if let Some(inc_raw) = read_sibling(&parent_fd, "scalar_increment") {
                        if !inc_raw.is_empty() && inc_raw.bytes().all(|b| b.is_ascii_digit()) {
                            if let Ok(inc) = inc_raw.parse::<u64>() {
                                if inc > 1 && !(n - lo as u64).is_multiple_of(inc) {
                                    return Err(HelperError::Rejected(format!(
                                        "value must step by {inc} from {lo}"
                                    )));
                                }
                            }
                        }
                    }
                    Ok(())
                }
                Some("enumeration") => {
                    let poss = read_sibling(&parent_fd, "possible_values").unwrap_or_default();
                    if !poss
                        .split(';')
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .any(|p| p == value)
                    {
                        return Err(HelperError::Rejected("value not in possible_values".into()));
                    }
                    Ok(())
                }
                None => {
                    // Fall back to possible_values on minimal fixtures; fail closed otherwise.
                    let poss = read_sibling(&parent_fd, "possible_values").ok_or_else(|| {
                        HelperError::Rejected("attribute type and bounds unreadable".into())
                    })?;
                    if !poss
                        .split(';')
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .any(|p| p == value)
                    {
                        return Err(HelperError::Rejected("value not in possible_values".into()));
                    }
                    Ok(())
                }
                _ => Err(HelperError::Rejected("unsupported attribute type".into())),
            }
        }
        RuleKind::Battery => {
            if let Some(typ) = read_sibling(parent_fd, "type") {
                if typ != "Battery" {
                    return Err(HelperError::Rejected("not a Battery power supply".into()));
                }
            }
            parse_ascii_uint(value, 20, 100, "charge threshold")?;
            Ok(())
        }
        RuleKind::KbdBrightness => {
            let mx = read_sibling(parent_fd, "max_brightness")
                .and_then(|s| {
                    if !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit()) {
                        s.parse::<u64>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(3);
            parse_ascii_uint(value, 0, mx, "brightness")?;
            Ok(())
        }
        RuleKind::KbdRgbMode => validate_space_ints(value, 6, 255),
        RuleKind::KbdRgbState => validate_space_ints(value, 5, 1),
        RuleKind::Fan => {
            let drv = read_sibling(parent_fd, "name");
            let allowed = match drv.as_deref() {
                Some("asus_custom_fan_curve") => true,
                Some("asus") => leaf.ends_with("_enable"),
                _ => false,
            };
            if !allowed {
                return Err(HelperError::Rejected(
                    "not an allowed ASUS fan hwmon node".into(),
                ));
            }
            if leaf.ends_with("_enable") {
                parse_ascii_uint(value, 0, 4, "pwm_enable")?;
            } else if leaf.ends_with("_temp") {
                parse_ascii_uint(value, 0, 125, "temperature")?;
            } else {
                parse_ascii_uint(value, 0, 255, "pwm")?;
            }
            Ok(())
        }
        RuleKind::CpuTurbo => {
            parse_ascii_uint(value, 0, 1, "cpu turbo")?;
            Ok(())
        }
        RuleKind::CpuEpp => {
            if !matches!(
                value,
                "default" | "performance" | "balance_performance" | "balance_power" | "power"
            ) {
                return Err(HelperError::Rejected("unknown CPU EPP preference".into()));
            }
            if let Some(avail) = read_sibling(parent_fd, "energy_performance_available_preferences")
            {
                if !avail.split_whitespace().any(|v| v == value) {
                    return Err(HelperError::Rejected(
                        "EPP preference not offered by cpufreq policy".into(),
                    ));
                }
            }
            Ok(())
        }
    }
}

fn validate_space_ints(value: &str, count: usize, hi: u64) -> Result<(), HelperError> {
    let parts: Vec<&str> = value.split(' ').collect();
    if parts.len() != count {
        return Err(HelperError::Rejected(format!("expected {count} integers")));
    }
    for p in parts {
        parse_ascii_uint(p, 0, hi, "field")?;
    }
    Ok(())
}

struct ValidatedTarget {
    real: PathBuf,
    parent_fd: OwnedFd,
    leaf: String,
    expected_dev: u64,
    expected_ino: u64,
}

fn validate_target(root: &Path, path: &str, value: &str) -> Result<ValidatedTarget, HelperError> {
    if path.as_bytes().contains(&0) || value.as_bytes().contains(&0) || !path.starts_with('/') {
        return Err(HelperError::Rejected("path must be absolute".into()));
    }
    if path.split('/').any(|seg| seg == "..") {
        return Err(HelperError::Rejected("path traversal not allowed".into()));
    }
    if !is_valid_value_chars(value) {
        return Err(HelperError::Rejected(
            "value contains disallowed characters".into(),
        ));
    }
    let lexical = lexical_normalize_rel(path)
        .ok_or_else(|| HelperError::Rejected("path must be absolute".into()))?;
    if !lexical.starts_with("sys/") {
        return Err(HelperError::Rejected("path is not under /sys".into()));
    }
    let base = fs::canonicalize(root).map_err(|_| HelperError::Rejected("invalid root".into()))?;
    let sys_root = base.join("sys");

    let joined = base.join(path.trim_start_matches('/'));
    let asked =
        fs::canonicalize(&joined).map_err(|_| HelperError::Rejected("no such attribute".into()))?;

    let rel = asked
        .strip_prefix(&base)
        .map_err(|_| HelperError::Rejected("path escapes root".into()))?;
    if !asked.starts_with(&sys_root) {
        return Err(HelperError::Rejected("path is not under /sys".into()));
    }

    let rel_str = rel
        .to_str()
        .ok_or_else(|| HelperError::Rejected("non-UTF8 resolved path".into()))?;
    let rule = match_rule(rel_str)
        .ok_or_else(|| HelperError::Rejected("path is not on the allow-list".into()))?;

    // Leaf-name equality safeguard prevents symlink aliasing across differently named attributes.
    let resolved_leaf = asked
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| HelperError::Rejected("no such attribute".into()))?
        .to_string();
    let lexical_leaf = Path::new(&lexical)
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| HelperError::Rejected("no such attribute".into()))?;
    if resolved_leaf != lexical_leaf {
        return Err(HelperError::Rejected(
            "symlink changed attribute filename".into(),
        ));
    }

    let parent_fd = open_parent_dirfd(&asked)?;
    let st = statat(
        &parent_fd,
        resolved_leaf.as_str(),
        AtFlags::SYMLINK_NOFOLLOW,
    )
    .map_err(|_| HelperError::Rejected("no such attribute".into()))?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(HelperError::Rejected("no such attribute".into()));
    }
    if matches!(
        rule,
        RuleKind::Armoury | RuleKind::NbWmiAttr | RuleKind::FanBoostMode
    ) && (st.st_mode & 0o222) == 0
    {
        return Err(HelperError::Rejected("attribute is read-only".into()));
    }

    validate_by_rule(rule, &parent_fd, &resolved_leaf, value)?;

    Ok(ValidatedTarget {
        real: asked,
        parent_fd,
        leaf: resolved_leaf,
        expected_dev: st.st_dev,
        expected_ino: st.st_ino,
    })
}

/// Validate `(path, value)` against `root` without opening for write.
pub fn validate_at(root: &Path, path: &str, value: &str) -> Result<PathBuf, HelperError> {
    validate_target(root, path, value).map(|v| v.real)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetWriteStatus {
    Written,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetWriteResult {
    pub path: String,
    pub status: TargetWriteStatus,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchWriteReport {
    pub results: Vec<TargetWriteResult>,
}

impl BatchWriteReport {
    pub fn all_ok(&self) -> bool {
        !self.results.is_empty()
            && self
                .results
                .iter()
                .all(|r| r.status == TargetWriteStatus::Written)
    }

    pub fn written_paths(&self) -> Vec<&str> {
        self.results
            .iter()
            .filter(|r| r.status == TargetWriteStatus::Written)
            .map(|r| r.path.as_str())
            .collect()
    }

    pub fn failed_entries(&self) -> Vec<(&str, &str)> {
        self.results
            .iter()
            .filter(|r| r.status == TargetWriteStatus::Failed)
            .map(|r| (r.path.as_str(), r.error.as_deref().unwrap_or("write error")))
            .collect()
    }

    pub fn skipped_paths(&self) -> Vec<&str> {
        self.results
            .iter()
            .filter(|r| r.status == TargetWriteStatus::Skipped)
            .map(|r| r.path.as_str())
            .collect()
    }

    pub fn format_summary(&self) -> String {
        let written = self.written_paths().join(",");
        let failed: Vec<String> = self
            .failed_entries()
            .into_iter()
            .map(|(p, e)| {
                let clean_err = e.replace([';', '\n', '\r', '[', ']', ','], " ");
                format!("{p}={clean_err}")
            })
            .collect();
        let skipped = self.skipped_paths().join(",");
        format!(
            "batch write partial/failed: written=[{written}] failed=[{}] skipped=[{skipped}]",
            failed.join(",")
        )
    }
}

/// Write sequentially to pre-opened targets, stopping on first error and reporting
/// exact per-target outcomes without claiming hardware rollback.
pub fn write_opened_targets<W: Write>(targets: Vec<(W, &str, String)>) -> BatchWriteReport {
    let mut results = Vec::with_capacity(targets.len());
    let mut iter = targets.into_iter();
    while let Some((mut file, value, label)) = iter.next() {
        match file.write_all(value.as_bytes()) {
            Ok(()) => results.push(TargetWriteResult {
                path: label,
                status: TargetWriteStatus::Written,
                error: None,
            }),
            Err(e) => {
                results.push(TargetWriteResult {
                    path: label,
                    status: TargetWriteStatus::Failed,
                    error: Some(e.to_string()),
                });
                for (_, _, rem_label) in iter {
                    results.push(TargetWriteResult {
                        path: rem_label,
                        status: TargetWriteStatus::Skipped,
                        error: None,
                    });
                }
                break;
            }
        }
    }
    BatchWriteReport { results }
}

/// Validate and open every target before writing any byte, then return per-target write outcomes.
pub fn write_batch_detailed_at(
    root: &Path,
    pairs: &[(&str, &str)],
) -> Result<BatchWriteReport, HelperError> {
    if pairs.is_empty() || pairs.len() > MAX_BATCH {
        return Err(HelperError::Rejected(format!(
            "batch must contain 1-{MAX_BATCH} entries"
        )));
    }
    let base = fs::canonicalize(root).map_err(|_| HelperError::Rejected("invalid root".into()))?;
    let sys_root = base.join("sys");

    let mut validated = Vec::with_capacity(pairs.len());
    for &(path, value) in pairs {
        validated.push((validate_target(root, path, value)?, value));
    }

    let mut files: Vec<(File, &str, String)> = Vec::with_capacity(validated.len());
    for (target, value) in validated {
        if !target.real.starts_with(&sys_root) {
            return Err(HelperError::Rejected("path is not under /sys".into()));
        }
        let fd = openat(
            &target.parent_fd,
            OsStr::from_bytes(target.leaf.as_bytes()),
            OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|e| HelperError::WriteFailed(format!("{}: {e}", target.real.display())))?;

        let opened = fstat(&fd)
            .map_err(|e| HelperError::WriteFailed(format!("{}: {e}", target.real.display())))?;
        if (opened.st_dev, opened.st_ino) != (target.expected_dev, target.expected_ino) {
            return Err(HelperError::Rejected(
                "attribute changed after validation".into(),
            ));
        }
        files.push((File::from(fd), value, target.real.display().to_string()));
    }

    Ok(write_opened_targets(files))
}

/// Validate and write `pairs` atomically (pre-open all descriptors before writing any byte).
pub fn write_batch_at(root: &Path, pairs: &[(&str, &str)]) -> Result<(), HelperError> {
    let report = write_batch_detailed_at(root, pairs)?;
    if report.all_ok() {
        Ok(())
    } else {
        Err(HelperError::WriteFailed(report.format_summary()))
    }
}

pub fn run_cli(args: &[String], root: &Path) -> i32 {
    if matches!(
        args.iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice(),
        ["--version"] | ["-V"]
    ) {
        println!("asusius-helper {VERSION}");
        return 0;
    }
    let pairs_owned: Vec<(&str, &str)> = match args {
        [cmd, path, value] if cmd == "write" => vec![(path.as_str(), value.as_str())],
        [cmd, rest @ ..]
            if cmd == "write-batch" && rest.len() >= 2 && rest.len().is_multiple_of(2) =>
        {
            rest.as_chunks::<2>()
                .0
                .iter()
                .map(|c| (c[0].as_str(), c[1].as_str()))
                .collect()
        }
        _ => {
            eprintln!("usage: asusius-helper [--version] write <sysfs path> <value> | write-batch <path> <value> ...");
            return 2;
        }
    };
    match write_batch_at(root, &pairs_owned) {
        Ok(()) => 0,
        Err(HelperError::Rejected(msg)) => {
            eprintln!("asusius-helper: rejected: {msg}");
            3
        }
        Err(HelperError::WriteFailed(msg)) => {
            eprintln!("asusius-helper: write failed: {msg}");
            4
        }
    }
}

#[cfg(test)]
mod cpu_tuning_tests {
    use super::*;

    #[test]
    fn cpu_turbo_and_epp_allowlist_validates_and_rejects_bad_values() {
        let root = std::env::temp_dir().join(format!("asusius-helper-cpu-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let no_turbo = root.join("sys/devices/system/cpu/intel_pstate/no_turbo");
        let boost = root.join("sys/devices/system/cpu/cpufreq/boost");
        let pol0 = root.join("sys/devices/system/cpu/cpufreq/policy0");
        fs::create_dir_all(no_turbo.parent().unwrap()).unwrap();
        fs::create_dir_all(&pol0).unwrap();
        fs::write(&no_turbo, "0\n").unwrap();
        fs::write(&boost, "1\n").unwrap();
        fs::write(
            pol0.join("energy_performance_available_preferences"),
            "default performance balance_performance balance_power power\n",
        )
        .unwrap();
        fs::write(pol0.join("energy_performance_preference"), "").unwrap();

        assert!(write_batch_at(
            &root,
            &[("/sys/devices/system/cpu/intel_pstate/no_turbo", "1")]
        )
        .is_ok());
        assert_eq!(fs::read_to_string(&no_turbo).unwrap().trim(), "1");
        assert!(write_batch_at(&root, &[("/sys/devices/system/cpu/cpufreq/boost", "0")]).is_ok());
        assert!(write_batch_at(
            &root,
            &[(
                "/sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference",
                "power"
            )]
        )
        .is_ok());
        assert_eq!(
            fs::read_to_string(pol0.join("energy_performance_preference"))
                .unwrap()
                .trim(),
            "power"
        );

        assert!(write_batch_at(
            &root,
            &[("/sys/devices/system/cpu/intel_pstate/no_turbo", "2")]
        )
        .is_err());
        assert!(write_batch_at(
            &root,
            &[(
                "/sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference",
                "turbo_fake"
            )]
        )
        .is_err());
        assert!(write_batch_at(
            &root,
            &[(
                "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor",
                "performance"
            )]
        )
        .is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_non_sys_symlink_and_accepts_usb_hid_asus_led() {
        let root = std::env::temp_dir().join(format!("asusius-helper-led-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let target = root.join("sys/devices/platform/asus-nb-wmi/boot_sound");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "1\n").unwrap();
        let tmp_dir = root.join("tmp");
        fs::create_dir_all(&tmp_dir).unwrap();
        let link = tmp_dir.join("boot_sound");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = match validate_target(&root, "/tmp/boot_sound", "0") {
            Err(e) => e,
            Ok(_) => panic!("expected symlink outside /sys to be rejected"),
        };
        assert!(
            format!("{err}").contains("not under /sys"),
            "unexpected error: {err}"
        );

        let usb_led = root.join(
            "sys/devices/pci0000:00/0000:00:14.0/usb1/1-2/leds/asus::kbd_backlight/brightness",
        );
        fs::create_dir_all(usb_led.parent().unwrap()).unwrap();
        fs::write(&usb_led, "1\n").unwrap();
        assert!(validate_target(
            &root,
            "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-2/leds/asus::kbd_backlight/brightness",
            "2"
        )
        .is_ok());

        let _ = fs::remove_dir_all(&root);
    }
}
