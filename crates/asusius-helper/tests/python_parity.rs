// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use asusius_helper::validate_at;
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn repo_src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("src")
        .canonicalize()
        .unwrap()
}

#[test]
fn rust_and_python_helper_have_100_percent_validation_parity() {
    let dir = tempdir().unwrap();
    let r = dir.path();

    mk(r, "sys/firmware/acpi/platform_profile", "balanced");
    mk(
        r,
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance",
    );
    let a = "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl";
    mk(r, &format!("{a}/type"), "integer");
    mk(r, &format!("{a}/min_value"), "5");
    mk(r, &format!("{a}/max_value"), "80");
    mk(r, &format!("{a}/scalar_increment"), "5");
    mk(r, &format!("{a}/current_value"), "40");

    let e = "sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target";
    mk(r, &format!("{e}/type"), "enumeration");
    mk(r, &format!("{e}/possible_values"), "75;80;87");
    mk(r, &format!("{e}/current_value"), "87");

    mk(
        r,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "100",
    );
    fs::create_dir_all(r.join("sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight"))
        .unwrap();
    mk(
        r,
        "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/brightness",
        "1",
    );
    mk(
        r,
        "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/max_brightness",
        "3",
    );
    mk(
        r,
        "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_mode",
        "0",
    );
    mk(
        r,
        "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_state",
        "0",
    );
    fs::create_dir_all(r.join("sys/class/leds")).unwrap();
    symlink(
        "../../devices/platform/asus-nb-wmi/leds/asus::kbd_backlight",
        r.join("sys/class/leds/asus::kbd_backlight"),
    )
    .unwrap();
    mk(r, "sys/class/hwmon/hwmon3/name", "asus_custom_fan_curve");
    mk(r, "sys/class/hwmon/hwmon3/pwm1_enable", "2");
    mk(r, "sys/class/hwmon/hwmon3/pwm1_auto_point1_temp", "40");
    mk(r, "sys/class/hwmon/hwmon3/pwm1_auto_point1_pwm", "50");
    mk(r, "sys/class/hwmon/hwmon4/name", "other");
    mk(r, "sys/class/hwmon/hwmon4/pwm1_auto_point1_pwm", "50");
    mk(r, "etc/passwd", "root");
    let evil = r.join("sys/class/firmware-attributes/asus-armoury/attributes/evil");
    fs::create_dir_all(&evil).unwrap();
    symlink(r.join("etc/passwd"), evil.join("current_value")).unwrap();

    let cases: Vec<(&str, &str)> = vec![
        // Valid cases
        ("/sys/firmware/acpi/platform_profile", "quiet"),
        ("/sys/firmware/acpi/platform_profile", "balanced"),
        ("/sys/firmware/acpi/platform_profile", "performance"),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "5",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "55",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "80",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target/current_value",
            "75",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target/current_value",
            "87",
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "20",
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "80",
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "100",
        ),
        ("/sys/class/leds/asus::kbd_backlight/brightness", "0"),
        ("/sys/class/leds/asus::kbd_backlight/brightness", "3"),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
            "0 0 142 42 68 1",
        ),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
            "1 1 1 0 1",
        ),
        ("/sys/class/hwmon/hwmon3/pwm1_enable", "0"),
        ("/sys/class/hwmon/hwmon3/pwm1_enable", "4"),
        ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_temp", "125"),
        ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_pwm", "255"),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
            "1 0 158 42 71 0",
        ),
        (
            "/sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/brightness",
            "2",
        ),
        (
            "/sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_mode",
            "0 0 255 255 255 1",
        ),
        (
            "/sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_state",
            "1 1 1 1 1",
        ),
        // Invalid cases
        ("/sys/firmware/acpi/platform_profile", "cool"),
        ("/sys/firmware/acpi/platform_profile", "turbo"),
        ("/sys/firmware/acpi/platform_profile", ""),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "4",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "7",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "81",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "-1",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "6;rm",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target/current_value",
            "90",
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "19",
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "101",
        ),
        ("/sys/class/leds/asus::kbd_backlight/brightness", "4"),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
            "0 0 256 0 0 0",
        ),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
            "0 0 0 0 0",
        ),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
            "1 1 2 0 1",
        ),
        ("/sys/class/hwmon/hwmon3/pwm1_enable", "5"),
        ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_temp", "126"),
        ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_pwm", "256"),
        ("/sys/class/hwmon/hwmon4/pwm1_auto_point1_pwm", "10"),
        ("/etc/passwd", "1"),
        ("/sys/../etc/passwd", "1"),
        ("relative/path", "1"),
        ("/sys/power/state", "mem"),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/evil/current_value",
            "1",
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/missing/current_value",
            "1",
        ),
        (
            "/sys/devices/platform/asus-nb-wmi/leds/evil_not_kbd/brightness",
            "1",
        ),
        (
            "/sys/devices/platform/bad;drv/leds/asus::kbd_backlight/brightness",
            "1",
        ),
    ];

    let payload = serde_json::to_string(&cases).unwrap();
    let py_script = r#"
import json, sys
from asusius import helper
root = sys.argv[1]
cases = json.loads(sys.argv[2])
out = []
for p, v in cases:
    try:
        helper.validate(p, v, root)
        out.append(True)
    except helper.Rejected:
        out.append(False)
print(json.dumps(out))
"#;
    let output = Command::new("python3")
        .arg("-c")
        .arg(py_script)
        .arg(r)
        .arg(&payload)
        .env("PYTHONPATH", repo_src_dir())
        .output()
        .expect("python3 available for parity check");
    assert!(
        output.status.success(),
        "python3 parity runner failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let py_results: Vec<bool> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(py_results.len(), cases.len());

    for ((path, val), py_ok) in cases.iter().zip(py_results) {
        let rust_ok = validate_at(r, path, val).is_ok();
        assert_eq!(
            rust_ok, py_ok,
            "parity mismatch for ({path:?}, {val:?}): rust={rust_ok}, python={py_ok}"
        );
    }
}
