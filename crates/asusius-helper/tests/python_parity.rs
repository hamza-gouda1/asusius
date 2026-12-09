// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use asusius_helper::validate_at;
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

#[test]
fn rust_helper_matches_canonical_validation_matrix() {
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

    let cases: Vec<(&str, &str, bool)> =
        vec![
        // Valid cases (23)
        ("/sys/firmware/acpi/platform_profile", "quiet", true),
        ("/sys/firmware/acpi/platform_profile", "balanced", true),
        ("/sys/firmware/acpi/platform_profile", "performance", true),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "5",
            true,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "55",
            true,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "80",
            true,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target/current_value",
            "75",
            true,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target/current_value",
            "87",
            true,
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "20",
            true,
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "80",
            true,
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "100",
            true,
        ),
        ("/sys/class/leds/asus::kbd_backlight/brightness", "0", true),
        ("/sys/class/leds/asus::kbd_backlight/brightness", "3", true),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
            "0 0 142 42 68 1",
            true,
        ),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
            "1 1 1 0 1",
            true,
        ),
        ("/sys/class/hwmon/hwmon3/pwm1_enable", "0", true),
        ("/sys/class/hwmon/hwmon3/pwm1_enable", "4", true),
        ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_temp", "125", true),
        ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_pwm", "255", true),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
            "1 0 158 42 71 0",
            true,
        ),
        (
            "/sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/brightness",
            "2",
            true,
        ),
        (
            "/sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_mode",
            "0 0 255 255 255 1",
            true,
        ),
        (
            "/sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_state",
            "1 1 1 1 1",
            true,
        ),
        // Invalid cases (25)
        ("/sys/firmware/acpi/platform_profile", "cool", false),
        ("/sys/firmware/acpi/platform_profile", "turbo", false),
        ("/sys/firmware/acpi/platform_profile", "", false),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "4",
            false,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "7",
            false,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "81",
            false,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "-1",
            false,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "6;rm",
            false,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target/current_value",
            "90",
            false,
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "19",
            false,
        ),
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "101",
            false,
        ),
        ("/sys/class/leds/asus::kbd_backlight/brightness", "4", false),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
            "0 0 256 0 0 0",
            false,
        ),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
            "0 0 0 0 0",
            false,
        ),
        (
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
            "1 1 2 0 1",
            false,
        ),
        ("/sys/class/hwmon/hwmon3/pwm1_enable", "5", false),
        ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_temp", "126", false),
        ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_pwm", "256", false),
        ("/sys/class/hwmon/hwmon4/pwm1_auto_point1_pwm", "10", false),
        ("/etc/passwd", "1", false),
        ("/sys/../etc/passwd", "1", false),
        ("relative/path", "1", false),
        ("/sys/power/state", "mem", false),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/evil/current_value",
            "1",
            false,
        ),
        (
            "/sys/class/firmware-attributes/asus-armoury/attributes/missing/current_value",
            "1",
            false,
        ),
        (
            "/sys/devices/platform/asus-nb-wmi/leds/evil_not_kbd/brightness",
            "1",
            false,
        ),
        (
            "/sys/devices/platform/bad;drv/leds/asus::kbd_backlight/brightness",
            "1",
            false,
        ),
    ];

    for (path, val, expected_ok) in cases {
        let rust_ok = validate_at(r, path, val).is_ok();
        assert_eq!(
            rust_ok, expected_ok,
            "validation mismatch for ({path:?}, {val:?}): got={rust_ok}, expected={expected_ok}"
        );
    }
}
