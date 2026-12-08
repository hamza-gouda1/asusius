// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use asusius_helper::{run_cli, validate_at, write_batch_at, HelperError};
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn fixture_root() -> tempfile::TempDir {
    let dir = tempdir().unwrap();
    let r = dir.path();
    mk(r, "sys/firmware/acpi/platform_profile", "balanced\n");
    mk(
        r,
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance\n",
    );
    let a = "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl";
    mk(r, &format!("{a}/type"), "integer\n");
    mk(r, &format!("{a}/min_value"), "15\n");
    mk(r, &format!("{a}/max_value"), "80\n");
    mk(r, &format!("{a}/scalar_increment"), "5\n");
    mk(r, &format!("{a}/current_value"), "45\n");

    let b = "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl2_sppt";
    mk(r, &format!("{b}/type"), "integer\n");
    mk(r, &format!("{b}/min_value"), "25\n");
    mk(r, &format!("{b}/max_value"), "115\n");
    mk(r, &format!("{b}/scalar_increment"), "1\n");
    mk(r, &format!("{b}/current_value"), "80\n");

    let e = "sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode";
    mk(r, &format!("{e}/type"), "enumeration\n");
    mk(r, &format!("{e}/possible_values"), "0;1;\n");
    mk(r, &format!("{e}/current_value"), "1\n");

    mk(
        r,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "80\n",
    );
    mk(
        r,
        "sys/class/power_supply/BAT1/charge_control_end_threshold",
        "80\n",
    );
    mk(r, "sys/class/leds/asus::kbd_backlight/brightness", "1\n");
    mk(
        r,
        "sys/class/leds/asus::kbd_backlight/max_brightness",
        "3\n",
    );
    mk(r, "sys/class/leds/asus::kbd_backlight/kbd_rgb_mode", "0\n");
    mk(r, "sys/class/leds/asus::kbd_backlight/kbd_rgb_state", "0\n");

    mk(r, "sys/class/hwmon/hwmon3/name", "asus_custom_fan_curve\n");
    for ch in 1..=3 {
        mk(r, &format!("sys/class/hwmon/hwmon3/pwm{ch}_enable"), "2\n");
        for pt in 1..=8 {
            mk(
                r,
                &format!("sys/class/hwmon/hwmon3/pwm{ch}_auto_point{pt}_temp"),
                "50\n",
            );
            mk(
                r,
                &format!("sys/class/hwmon/hwmon3/pwm{ch}_auto_point{pt}_pwm"),
                "100\n",
            );
        }
    }
    mk(
        r,
        "sys/devices/virtual/hwmon/hwmon9/name",
        "asus_custom_fan_curve\n",
    );
    mk(r, "sys/devices/virtual/hwmon/hwmon9/pwm1_enable", "2\n");
    mk(r, "etc/passwd", "root\n");
    dir
}

macro_rules! allow_case {
    ($name:ident, $path:expr, $val:expr) => {
        #[test]
        fn $name() {
            let dir = fixture_root();
            assert!(validate_at(dir.path(), $path, $val).is_ok());
            assert!(write_batch_at(dir.path(), &[($path, $val)]).is_ok());
        }
    };
}

macro_rules! reject_case {
    ($name:ident, $path:expr, $val:expr) => {
        #[test]
        fn $name() {
            let dir = fixture_root();
            assert!(matches!(
                write_batch_at(dir.path(), &[($path, $val)]),
                Err(HelperError::Rejected(_))
            ));
        }
    };
}

// Allowlist valid boundaries
allow_case!(
    allow_prof_quiet,
    "/sys/firmware/acpi/platform_profile",
    "quiet"
);
allow_case!(
    allow_prof_balanced,
    "/sys/firmware/acpi/platform_profile",
    "balanced"
);
allow_case!(
    allow_prof_performance,
    "/sys/firmware/acpi/platform_profile",
    "performance"
);
allow_case!(
    allow_pl1_min,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "15"
);
allow_case!(
    allow_pl1_mid,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "50"
);
allow_case!(
    allow_pl1_max,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "80"
);
allow_case!(
    allow_pl2_min,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl2_sppt/current_value",
    "25"
);
allow_case!(
    allow_pl2_max,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl2_sppt/current_value",
    "115"
);
allow_case!(
    allow_mux_0,
    "/sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value",
    "0"
);
allow_case!(
    allow_mux_1,
    "/sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value",
    "1"
);
allow_case!(
    allow_bat0_20,
    "/sys/class/power_supply/BAT0/charge_control_end_threshold",
    "20"
);
allow_case!(
    allow_bat0_80,
    "/sys/class/power_supply/BAT0/charge_control_end_threshold",
    "80"
);
allow_case!(
    allow_bat0_100,
    "/sys/class/power_supply/BAT0/charge_control_end_threshold",
    "100"
);
allow_case!(
    allow_bat1_60,
    "/sys/class/power_supply/BAT1/charge_control_end_threshold",
    "60"
);
allow_case!(
    allow_kbd_0,
    "/sys/class/leds/asus::kbd_backlight/brightness",
    "0"
);
allow_case!(
    allow_kbd_1,
    "/sys/class/leds/asus::kbd_backlight/brightness",
    "1"
);
allow_case!(
    allow_kbd_2,
    "/sys/class/leds/asus::kbd_backlight/brightness",
    "2"
);
allow_case!(
    allow_kbd_3,
    "/sys/class/leds/asus::kbd_backlight/brightness",
    "3"
);
allow_case!(
    allow_rgb_mode_zeros,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
    "0 0 0 0 0 0"
);
allow_case!(
    allow_rgb_mode_max,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
    "255 255 255 255 255 255"
);
allow_case!(
    allow_rgb_state_zeros,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
    "0 0 0 0 0"
);
allow_case!(
    allow_rgb_state_ones,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
    "1 1 1 1 1"
);
allow_case!(
    allow_fan_pwm1_en_0,
    "/sys/class/hwmon/hwmon3/pwm1_enable",
    "0"
);
allow_case!(
    allow_fan_pwm1_en_4,
    "/sys/class/hwmon/hwmon3/pwm1_enable",
    "4"
);
allow_case!(
    allow_fan_pwm2_en_2,
    "/sys/class/hwmon/hwmon3/pwm2_enable",
    "2"
);
allow_case!(
    allow_fan_pwm3_en_1,
    "/sys/class/hwmon/hwmon3/pwm3_enable",
    "1"
);
allow_case!(
    allow_fan_pt1_temp_0,
    "/sys/class/hwmon/hwmon3/pwm1_auto_point1_temp",
    "0"
);
allow_case!(
    allow_fan_pt1_temp_125,
    "/sys/class/hwmon/hwmon3/pwm1_auto_point1_temp",
    "125"
);
allow_case!(
    allow_fan_pt8_pwm_255,
    "/sys/class/hwmon/hwmon3/pwm2_auto_point8_pwm",
    "255"
);
allow_case!(
    allow_fan_pt8_temp_95,
    "/sys/class/hwmon/hwmon3/pwm3_auto_point8_temp",
    "95"
);
allow_case!(
    allow_virtual_hwmon,
    "/sys/devices/virtual/hwmon/hwmon9/pwm1_enable",
    "2"
);

// Hostile path & value rejection matrix
reject_case!(rej_prof_cool, "/sys/firmware/acpi/platform_profile", "cool");
reject_case!(
    rej_prof_turbo,
    "/sys/firmware/acpi/platform_profile",
    "turbo"
);
reject_case!(rej_prof_empty, "/sys/firmware/acpi/platform_profile", "");
reject_case!(
    rej_prof_space,
    "/sys/firmware/acpi/platform_profile",
    "quiet "
);
reject_case!(
    rej_pl1_below,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "14"
);
reject_case!(
    rej_pl1_above,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "81"
);
reject_case!(
    rej_pl1_step_16,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "16"
);
reject_case!(
    rej_pl1_step_47,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "47"
);
reject_case!(
    rej_pl1_neg,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "-5"
);
reject_case!(
    rej_pl1_hex,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "0x20"
);
reject_case!(
    rej_pl1_unicode_digit,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "5²"
);
reject_case!(
    rej_pl1_oversized_digits,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
    "00000000050"
);
reject_case!(
    rej_mux_2,
    "/sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value",
    "2"
);
reject_case!(
    rej_mux_empty,
    "/sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value",
    ""
);
reject_case!(
    rej_bat_0,
    "/sys/class/power_supply/BAT0/charge_control_end_threshold",
    "0"
);
reject_case!(
    rej_bat_19,
    "/sys/class/power_supply/BAT0/charge_control_end_threshold",
    "19"
);
reject_case!(
    rej_bat_101,
    "/sys/class/power_supply/BAT0/charge_control_end_threshold",
    "101"
);
reject_case!(
    rej_bat_plus,
    "/sys/class/power_supply/BAT0/charge_control_end_threshold",
    "+80"
);
reject_case!(
    rej_kbd_4,
    "/sys/class/leds/asus::kbd_backlight/brightness",
    "4"
);
reject_case!(
    rej_kbd_neg,
    "/sys/class/leds/asus::kbd_backlight/brightness",
    "-1"
);
reject_case!(
    rej_rgb_mode_5_ints,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
    "0 0 0 0 0"
);
reject_case!(
    rej_rgb_mode_7_ints,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
    "0 0 0 0 0 0 0"
);
reject_case!(
    rej_rgb_mode_256,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
    "0 0 256 0 0 0"
);
reject_case!(
    rej_rgb_mode_double_space,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
    "0  0 0 0 0 0"
);
reject_case!(
    rej_rgb_state_2,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
    "1 0 2 0 1"
);
reject_case!(
    rej_rgb_state_4_ints,
    "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
    "1 0 1 0"
);
reject_case!(rej_fan_en_5, "/sys/class/hwmon/hwmon3/pwm1_enable", "5");
reject_case!(
    rej_fan_temp_126,
    "/sys/class/hwmon/hwmon3/pwm1_auto_point1_temp",
    "126"
);
reject_case!(
    rej_fan_pwm_256,
    "/sys/class/hwmon/hwmon3/pwm1_auto_point1_pwm",
    "256"
);
reject_case!(rej_fan_pwm4, "/sys/class/hwmon/hwmon3/pwm4_enable", "1");
reject_case!(
    rej_fan_pt0,
    "/sys/class/hwmon/hwmon3/pwm1_auto_point0_pwm",
    "10"
);
reject_case!(
    rej_fan_pt9,
    "/sys/class/hwmon/hwmon3/pwm1_auto_point9_pwm",
    "10"
);
reject_case!(rej_path_rel, "sys/firmware/acpi/platform_profile", "quiet");
reject_case!(rej_path_etc, "/etc/passwd", "x");
reject_case!(rej_path_shadow, "/etc/shadow", "x");
reject_case!(rej_path_sys_power, "/sys/power/state", "mem");
reject_case!(rej_path_trav_1, "/sys/../etc/passwd", "x");
reject_case!(
    rej_path_trav_2,
    "/sys/class/power_supply/BAT0/../../../etc/passwd",
    "x"
);
reject_case!(
    rej_path_bat_status,
    "/sys/class/power_supply/BAT0/status",
    "Full"
);
reject_case!(
    rej_path_ac0,
    "/sys/class/power_supply/AC0/charge_control_end_threshold",
    "80"
);
reject_case!(
    rej_path_non_kbd_led,
    "/sys/class/leds/input0::capslock/brightness",
    "1"
);
reject_case!(
    rej_path_armoury_min,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/min_value",
    "1"
);
reject_case!(
    rej_path_armoury_type,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/type",
    "integer"
);
reject_case!(
    rej_val_semicolon_cmd,
    "/sys/firmware/acpi/platform_profile",
    "quiet;sh"
);
reject_case!(
    rej_val_dollar,
    "/sys/firmware/acpi/platform_profile",
    "$(id)"
);
reject_case!(
    rej_val_backtick,
    "/sys/firmware/acpi/platform_profile",
    "`id`"
);
reject_case!(
    rej_val_pipe,
    "/sys/firmware/acpi/platform_profile",
    "quiet|cat"
);
reject_case!(rej_val_amp, "/sys/firmware/acpi/platform_profile", "quiet&");
reject_case!(
    rej_val_newline,
    "/sys/firmware/acpi/platform_profile",
    "quiet\n"
);
reject_case!(
    rej_val_nul,
    "/sys/firmware/acpi/platform_profile",
    "quiet\0"
);
reject_case!(
    rej_val_over_64,
    "/sys/firmware/acpi/platform_profile",
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
);

#[test]
fn rejects_corrupt_armoury_sibling_files() {
    let dir = fixture_root();
    let r = dir.path();
    let c = "sys/class/firmware-attributes/asus-armoury/attributes/corrupt";
    mk(r, &format!("{c}/type"), "string\n");
    mk(r, &format!("{c}/current_value"), "hello\n");
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/class/firmware-attributes/asus-armoury/attributes/corrupt/current_value",
                "world"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn rejects_missing_armoury_min_max_files() {
    let dir = fixture_root();
    let r = dir.path();
    let c = "sys/class/firmware-attributes/asus-armoury/attributes/incomplete";
    mk(r, &format!("{c}/type"), "integer\n");
    mk(r, &format!("{c}/current_value"), "10\n");
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/class/firmware-attributes/asus-armoury/attributes/incomplete/current_value",
                "10"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn rejects_symlinked_sibling_bounds_file() {
    let dir = fixture_root();
    let r = dir.path();
    let c = r.join("sys/class/firmware-attributes/asus-armoury/attributes/symbound");
    fs::create_dir_all(&c).unwrap();
    fs::write(c.join("type"), "integer\n").unwrap();
    fs::write(c.join("min_value"), "1\n").unwrap();
    fs::write(c.join("current_value"), "5\n").unwrap();
    let ext_max = r.join("etc/max_value");
    fs::write(&ext_max, "9999\n").unwrap();
    symlink(&ext_max, c.join("max_value")).unwrap();
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/class/firmware-attributes/asus-armoury/attributes/symbound/current_value",
                "50"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn kbd_brightness_falls_back_to_3_when_max_brightness_corrupt() {
    let dir = fixture_root();
    let r = dir.path();
    mk(
        r,
        "sys/class/leds/asus::kbd_backlight/max_brightness",
        "bad\n",
    );
    assert!(write_batch_at(
        r,
        &[("/sys/class/leds/asus::kbd_backlight/brightness", "3")]
    )
    .is_ok());
    assert!(matches!(
        write_batch_at(
            r,
            &[("/sys/class/leds/asus::kbd_backlight/brightness", "4")]
        ),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn cli_usage_errors_for_missing_and_odd_batch_args() {
    let dir = fixture_root();
    assert_eq!(run_cli(&[], dir.path()), 2);
    assert_eq!(run_cli(&["write".into()], dir.path()), 2);
    assert_eq!(run_cli(&["write".into(), "/a".into()], dir.path()), 2);
    assert_eq!(run_cli(&["write-batch".into()], dir.path()), 2);
    assert_eq!(
        run_cli(
            &["write-batch".into(), "/a".into(), "1".into(), "/b".into()],
            dir.path()
        ),
        2
    );
}
