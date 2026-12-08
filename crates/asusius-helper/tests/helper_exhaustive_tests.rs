// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::fs::symlink;

use asusius_helper::{write_batch_at, HelperError, MAX_BATCH};
use tempfile::tempdir;

fn allow(root: &std::path::Path, sys_rel: &str, val: &str) {
    let disk_path = root.join(sys_rel.trim_start_matches('/'));
    fs::create_dir_all(disk_path.parent().unwrap()).unwrap();
    fs::write(&disk_path, "0\n").unwrap();
    write_batch_at(root, &[(sys_rel, val)]).unwrap();
}

fn reject(root: &std::path::Path, sys_path: &str, val: &str) {
    let r = write_batch_at(root, &[(sys_path, val)]);
    assert!(
        matches!(r, Err(HelperError::Rejected(_))),
        "expected rejection for {sys_path}={val:?}, got {r:?}"
    );
}

// ---------- Profile bounds ----------

macro_rules! allow_profile {
    ($name:ident, $prof:literal) => {
        #[test]
        fn $name() {
            let td = tempdir().unwrap();
            let p = td.path().join("sys/firmware/acpi/platform_profile");
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "balanced\n").unwrap();
            write_batch_at(td.path(), &[("/sys/firmware/acpi/platform_profile", $prof)]).unwrap();
        }
    };
}

allow_profile!(allow_prof_low_power, "low-power");
allow_profile!(allow_prof_quiet, "quiet");
allow_profile!(allow_prof_cool, "cool");
allow_profile!(allow_prof_balanced, "balanced");
allow_profile!(allow_prof_bal_perf, "balanced-performance");
allow_profile!(allow_prof_performance, "performance");

macro_rules! rej_profile {
    ($name:ident, $val:expr) => {
        #[test]
        fn $name() {
            let td = tempdir().unwrap();
            let p = td.path().join("sys/firmware/acpi/platform_profile");
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "balanced\n").unwrap();
            reject(td.path(), "/sys/firmware/acpi/platform_profile", $val);
        }
    };
}

rej_profile!(rej_prof_empty, "");
rej_profile!(rej_prof_space, " ");
rej_profile!(rej_prof_newline, "balanced\n");
rej_profile!(rej_prof_turbo, "turbo");
rej_profile!(rej_prof_upper, "Balanced");
rej_profile!(rej_prof_shell, "balanced;id");

// ---------- Battery threshold ----------

macro_rules! allow_bat {
    ($name:ident, $bat:literal, $val:literal) => {
        #[test]
        fn $name() {
            let td = tempdir().unwrap();
            allow(
                td.path(),
                concat!(
                    "/sys/class/power_supply/",
                    $bat,
                    "/charge_control_end_threshold"
                ),
                $val,
            );
        }
    };
}

allow_bat!(allow_bat0_20, "BAT0", "20");
allow_bat!(allow_bat0_40, "BAT0", "40");
allow_bat!(allow_bat0_60, "BAT0", "60");
allow_bat!(allow_bat0_80, "BAT0", "80");
allow_bat!(allow_bat0_95, "BAT0", "95");
allow_bat!(allow_bat1_100, "BAT1", "100");
allow_bat!(allow_bat2_50, "BAT2", "50");

macro_rules! rej_bat {
    ($name:ident, $bat:literal, $val:expr) => {
        #[test]
        fn $name() {
            let td = tempdir().unwrap();
            let rel = concat!(
                "sys/class/power_supply/",
                $bat,
                "/charge_control_end_threshold"
            );
            let p = td.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "80\n").unwrap();
            reject(td.path(), &format!("/{rel}"), $val);
        }
    };
}

rej_bat!(rej_bat_0, "BAT0", "0");
rej_bat!(rej_bat_19, "BAT0", "19");
rej_bat!(rej_bat_101, "BAT0", "101");
rej_bat!(rej_bat_neg, "BAT0", "-50");
rej_bat!(rej_bat_plus, "BAT0", "+80");
rej_bat!(rej_bat_leading_space, "BAT0", " 80");
rej_bat!(rej_bat_float, "BAT0", "80.0");
rej_bat!(rej_bat_hex, "BAT0", "0x50");
rej_bat!(rej_bat_unicode_digit, "BAT0", "٨٠");
rej_bat!(rej_bat_wrong_dev_ac, "AC0", "80");

// ---------- Keyboard backlight & RGB ----------

#[test]
fn accepts_kbd_brightness_within_max_brightness() {
    let td = tempdir().unwrap();
    let dir = td.path().join("sys/class/leds/asus::kbd_backlight");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("max_brightness"), "3\n").unwrap();
    fs::write(dir.join("brightness"), "0\n").unwrap();
    let target = "/sys/class/leds/asus::kbd_backlight/brightness";
    for lvl in ["0", "1", "2", "3"] {
        write_batch_at(td.path(), &[(target, lvl)]).unwrap();
    }
    reject(td.path(), target, "4");
    reject(td.path(), target, "-1");
    reject(td.path(), target, "+1");
}

#[test]
fn kbd_brightness_defaults_to_safe_cap_3_without_max_brightness_sibling() {
    let td = tempdir().unwrap();
    let dir = td.path().join("sys/class/leds/asus::kbd_backlight");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("brightness"), "0\n").unwrap();
    write_batch_at(
        td.path(),
        &[("/sys/class/leds/asus::kbd_backlight/brightness", "3")],
    )
    .unwrap();
    reject(
        td.path(),
        "/sys/class/leds/asus::kbd_backlight/brightness",
        "4",
    );
}

#[test]
fn accepts_kbd_rgb_mode_six_tokens_and_rejects_bad_lengths() {
    let td = tempdir().unwrap();
    let dir = td.path().join("sys/class/leds/asus::kbd_backlight");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("kbd_rgb_mode"), "0 0 0 0 0 0\n").unwrap();
    let target = "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode";
    write_batch_at(td.path(), &[(target, "1 0 255 0 128 2")]).unwrap();
    reject(td.path(), target, "1 0 255 0 128");
    reject(td.path(), target, "1 0 256 0 128 2");
    reject(td.path(), target, "1 0 255 0 128 2 9");
}

#[test]
fn accepts_kbd_rgb_state_and_rejects_non_zero_first_or_oob() {
    let td = tempdir().unwrap();
    let dir = td.path().join("sys/class/leds/asus::kbd_backlight");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("kbd_rgb_state"), "1 1 1 1 1\n").unwrap();
    let target = "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state";
    write_batch_at(td.path(), &[(target, "1 1 1 1 1")]).unwrap();
    reject(td.path(), target, "1 1 1 1");
    reject(td.path(), target, "2 1 1 1 1");
}

// ---------- Armoury firmware bounds & increment ----------

#[test]
fn armoury_checks_min_max_and_scalar_increment() {
    let td = tempdir().unwrap();
    let dir = td
        .path()
        .join("sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("type"), "integer\n").unwrap();
    fs::write(dir.join("current_value"), "35\n").unwrap();
    fs::write(dir.join("min_value"), "15\n").unwrap();
    fs::write(dir.join("max_value"), "115\n").unwrap();
    fs::write(dir.join("scalar_increment"), "5\n").unwrap();

    let cv = "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value";
    write_batch_at(td.path(), &[(cv, "45")]).unwrap();
    reject(td.path(), cv, "10");
    reject(td.path(), cv, "120");
    reject(td.path(), cv, "47");
}

#[test]
fn armoury_rejects_unbounded_negative_min() {
    let td = tempdir().unwrap();
    let dir = td
        .path()
        .join("sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl2_sppt");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("type"), "integer\n").unwrap();
    fs::write(dir.join("current_value"), "45\n").unwrap();
    fs::write(dir.join("min_value"), "-1\n").unwrap();
    fs::write(dir.join("max_value"), "150\n").unwrap();
    reject(
        td.path(),
        "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl2_sppt/current_value",
        "45",
    );
}

// ---------- Fan hwmon allowlist ----------

macro_rules! allow_hwmon {
    ($name:ident, $leaf:literal, $val:literal) => {
        #[test]
        fn $name() {
            let td = tempdir().unwrap();
            let dir = td.path().join("sys/class/hwmon/hwmon3");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("name"), "asus_custom_fan_curve\n").unwrap();
            fs::write(dir.join($leaf), "0\n").unwrap();
            let p = concat!("/sys/class/hwmon/hwmon3/", $leaf);
            write_batch_at(td.path(), &[(p, $val)]).unwrap();
        }
    };
}

allow_hwmon!(allow_pwm1_enable_1, "pwm1_enable", "1");
allow_hwmon!(allow_pwm1_enable_2, "pwm1_enable", "2");
allow_hwmon!(allow_pwm2_enable_2, "pwm2_enable", "2");
allow_hwmon!(allow_pwm1_p1_temp_40, "pwm1_auto_point1_temp", "40");
allow_hwmon!(allow_pwm1_p8_temp_100, "pwm1_auto_point8_temp", "100");
allow_hwmon!(allow_pwm1_p1_pwm_255, "pwm1_auto_point1_pwm", "255");
allow_hwmon!(allow_pwm2_p8_pwm_128, "pwm2_auto_point8_pwm", "128");

macro_rules! rej_hwmon {
    ($name:ident, $leaf:literal, $val:expr) => {
        #[test]
        fn $name() {
            let td = tempdir().unwrap();
            let dir = td.path().join("sys/class/hwmon/hwmon3");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join($leaf), "0\n").unwrap();
            reject(td.path(), &concat!("/sys/class/hwmon/hwmon3/", $leaf), $val);
        }
    };
}

rej_hwmon!(rej_pwm1_enable_9, "pwm1_enable", "9");
rej_hwmon!(rej_pwm1_enable_4, "pwm1_enable", "4");
rej_hwmon!(rej_pwm1_temp_121, "pwm1_auto_point1_temp", "121");
rej_hwmon!(rej_pwm1_pwm_256, "pwm1_auto_point1_pwm", "256");
rej_hwmon!(rej_pwm1_input_ro, "pwm1_input", "100");
rej_hwmon!(rej_fan1_input_ro, "fan1_input", "2000");

// ---------- Hostile path & symlink & special-file attacks ----------

#[test]
fn rejects_dotdot_traversal_and_relative_paths() {
    let td = tempdir().unwrap();
    let root = td.path();
    fs::create_dir_all(root.join("sys/firmware/acpi")).unwrap();
    fs::write(
        root.join("sys/firmware/acpi/platform_profile"),
        "balanced\n",
    )
    .unwrap();
    reject(root, "/sys/firmware/acpi/../../etc/passwd", "balanced");
    reject(root, "sys/firmware/acpi/platform_profile", "balanced");
    reject(root, "/etc/shadow", "balanced");
    reject(root, "/sys/../../../etc/passwd", "balanced");
}

#[test]
fn rejects_nul_byte_and_control_bytes_in_path_or_value() {
    let td = tempdir().unwrap();
    let root = td.path();
    let p = root.join("sys/firmware/acpi/platform_profile");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, "balanced\n").unwrap();
    reject(root, "/sys/firmware/acpi/platform_profile\0", "quiet");
    reject(root, "/sys/firmware/acpi/platform_profile", "quiet\0");
    reject(root, "/sys/firmware/acpi/platform_profile", "quiet\r");
    reject(root, "/sys/firmware/acpi/platform_profile", "quiet\t");
}

#[test]
fn rejects_symlink_leaf_and_symlink_parent_escaping_sys() {
    let td = tempdir().unwrap();
    let root = td.path();
    let outside = root.join("outside_secret");
    fs::write(&outside, "secret\n").unwrap();
    fs::create_dir_all(root.join("sys/firmware/acpi")).unwrap();
    let link = root.join("sys/firmware/acpi/platform_profile");
    symlink(&outside, &link).unwrap();
    reject(root, "/sys/firmware/acpi/platform_profile", "quiet");

    let esc_dir = root.join("sys/class/power_supply/BAT0");
    fs::create_dir_all(esc_dir.parent().unwrap()).unwrap();
    let ext_dir = root.join("escape_dir");
    fs::create_dir_all(&ext_dir).unwrap();
    fs::write(ext_dir.join("charge_control_end_threshold"), "80\n").unwrap();
    symlink(&ext_dir, &esc_dir).unwrap();
    reject(
        root,
        "/sys/class/power_supply/BAT0/charge_control_end_threshold",
        "60",
    );
}

#[test]
fn rejects_directory_target_and_non_existent_leaf() {
    let td = tempdir().unwrap();
    let dir = td.path().join("sys/firmware/acpi/platform_profile");
    fs::create_dir_all(&dir).unwrap();
    reject(td.path(), "/sys/firmware/acpi/platform_profile", "quiet");
    let missing = td
        .path()
        .join("sys/class/power_supply/BAT0/charge_control_end_threshold");
    fs::create_dir_all(missing.parent().unwrap()).unwrap();
    reject(
        td.path(),
        "/sys/class/power_supply/BAT0/charge_control_end_threshold",
        "80",
    );
}

#[test]
fn rejects_empty_batch_and_batch_over_64() {
    let td = tempdir().unwrap();
    let p = td.path().join("sys/firmware/acpi/platform_profile");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, "balanced\n").unwrap();
    assert!(matches!(
        write_batch_at(td.path(), &[]),
        Err(HelperError::Rejected(_))
    ));
    let target = "/sys/firmware/acpi/platform_profile";
    let pairs: Vec<(&str, &str)> = (0..=MAX_BATCH).map(|_| (target, "quiet")).collect();
    assert!(matches!(
        write_batch_at(td.path(), &pairs),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn rejects_entire_batch_if_last_item_invalid_leaving_first_untouched() {
    let td = tempdir().unwrap();
    let p = td.path().join("sys/firmware/acpi/platform_profile");
    let b = td
        .path()
        .join("sys/class/power_supply/BAT0/charge_control_end_threshold");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::create_dir_all(b.parent().unwrap()).unwrap();
    fs::write(&p, "balanced\n").unwrap();
    fs::write(&b, "80\n").unwrap();
    let res = write_batch_at(
        td.path(),
        &[
            ("/sys/firmware/acpi/platform_profile", "performance"),
            (
                "/sys/class/power_supply/BAT0/charge_control_end_threshold",
                "10",
            ),
        ],
    );
    assert!(matches!(res, Err(HelperError::Rejected(_))));
    assert_eq!(fs::read_to_string(&p).unwrap().trim(), "balanced");
}

// ---------- Additional Allowlist & Enumeration & Fan/Bat Matrix ----------

macro_rules! rej_armoury_bad_name {
    ($fn_name:ident, $attr:literal) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let dir = td.path().join(concat!(
                "sys/class/firmware-attributes/asus-armoury/attributes/",
                $attr
            ));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("type"), "integer\n").unwrap();
            fs::write(dir.join("current_value"), "10\n").unwrap();
            fs::write(dir.join("min_value"), "0\n").unwrap();
            fs::write(dir.join("max_value"), "100\n").unwrap();
            let path = concat!(
                "/sys/class/firmware-attributes/asus-armoury/attributes/",
                $attr,
                "/current_value"
            );
            reject(td.path(), path, "20");
        }
    };
}

rej_armoury_bad_name!(rej_arm_upper, "PPT_PL1");
rej_armoury_bad_name!(rej_arm_dash, "ppt-pl1");
rej_armoury_bad_name!(rej_arm_dot, "ppt.pl1");
rej_armoury_bad_name!(rej_arm_space, "ppt pl1");

#[test]
fn accepts_armoury_enumeration_attribute_valid_and_rejects_unlisted() {
    let td = tempdir().unwrap();
    let dir = td
        .path()
        .join("sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("type"), "enumeration\n").unwrap();
    fs::write(dir.join("possible_values"), "0;1\n").unwrap();
    fs::write(dir.join("current_value"), "1\n").unwrap();
    let p = "/sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value";
    write_batch_at(td.path(), &[(p, "0")]).unwrap();
    reject(td.path(), p, "2");
    reject(td.path(), p, "");
}

macro_rules! rej_value_ctrl_char {
    ($fn_name:ident, $val:expr) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let p = td.path().join("sys/firmware/acpi/platform_profile");
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "balanced\n").unwrap();
            reject(td.path(), "/sys/firmware/acpi/platform_profile", $val);
        }
    };
}

rej_value_ctrl_char!(rej_ctrl_bel, "quiet\x07");
rej_value_ctrl_char!(rej_ctrl_esc, "quiet\x1b");
rej_value_ctrl_char!(rej_ctrl_vtab, "quiet\x0b");
rej_value_ctrl_char!(rej_ctrl_ff, "quiet\x0c");
rej_value_ctrl_char!(rej_ctrl_del, "quiet\x7f");
rej_value_ctrl_char!(rej_ctrl_bidi, "quiet\u{202E}");

macro_rules! hwmon_all_channels_case {
    ($fn_name:ident, $chan:literal, $pt:literal, $temp:literal, $pwm:literal) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let dir = td.path().join("sys/class/hwmon/hwmon4");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("name"), "asus_custom_fan_curve\n").unwrap();
            let tl = concat!("pwm", $chan, "_auto_point", $pt, "_temp");
            let pl = concat!("pwm", $chan, "_auto_point", $pt, "_pwm");
            fs::write(dir.join(tl), "40\n").unwrap();
            fs::write(dir.join(pl), "40\n").unwrap();
            let tp = concat!(
                "/sys/class/hwmon/hwmon4/pwm",
                $chan,
                "_auto_point",
                $pt,
                "_temp"
            );
            let pp = concat!(
                "/sys/class/hwmon/hwmon4/pwm",
                $chan,
                "_auto_point",
                $pt,
                "_pwm"
            );
            write_batch_at(td.path(), &[(tp, $temp), (pp, $pwm)]).unwrap();
        }
    };
}

hwmon_all_channels_case!(hw_c1_p2, "1", "2", "45", "55");
hwmon_all_channels_case!(hw_c1_p4, "1", "4", "65", "120");
hwmon_all_channels_case!(hw_c2_p3, "2", "3", "55", "90");
hwmon_all_channels_case!(hw_c2_p6, "2", "6", "80", "180");
hwmon_all_channels_case!(hw_c3_p1, "3", "1", "35", "30");
hwmon_all_channels_case!(hw_c3_p8, "3", "8", "95", "255");

macro_rules! rej_wrong_sysfs_leaf {
    ($fn_name:ident, $sys_path:literal, $val:literal) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let p = td.path().join($sys_path.trim_start_matches('/'));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "0\n").unwrap();
            reject(td.path(), $sys_path, $val);
        }
    };
}

rej_wrong_sysfs_leaf!(
    rej_leaf_power_now,
    "/sys/class/power_supply/BAT0/power_now",
    "0"
);
rej_wrong_sysfs_leaf!(
    rej_leaf_fan1_label,
    "/sys/class/hwmon/hwmon3/fan1_label",
    "cpu"
);
rej_wrong_sysfs_leaf!(
    rej_leaf_arm_min,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/min_value",
    "15"
);
rej_wrong_sysfs_leaf!(
    rej_leaf_arm_max,
    "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/max_value",
    "90"
);
rej_wrong_sysfs_leaf!(rej_leaf_dmi_board, "/sys/class/dmi/id/board_name", "OTHER");
rej_wrong_sysfs_leaf!(
    rej_leaf_choices,
    "/sys/firmware/acpi/platform_profile_choices",
    "quiet"
);
rej_wrong_sysfs_leaf!(
    rej_leaf_kbd_max,
    "/sys/class/leds/asus::kbd_backlight/max_brightness",
    "9"
);
rej_wrong_sysfs_leaf!(
    rej_leaf_bat_cap,
    "/sys/class/power_supply/BAT0/capacity",
    "100"
);
rej_wrong_sysfs_leaf!(
    rej_leaf_pci_power,
    "/sys/bus/pci/devices/0000:01:00.0/power/control",
    "on"
);
rej_wrong_sysfs_leaf!(
    rej_leaf_acpi_wakeup,
    "/sys/devices/LNXSYSTM:00/power/wakeup",
    "disabled"
);
