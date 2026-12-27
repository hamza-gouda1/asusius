// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use asusius_helper::{validate_at, write_batch_at, HelperError};
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn assert_rejected(root: &Path, path: &str, value: &str) {
    let err = write_batch_at(root, &[(path, value)]).unwrap_err();
    assert!(
        matches!(err, HelperError::Rejected(_)),
        "expected Rejected for ({path}, {value}), got {err:?}"
    );
}

#[test]
fn platform_hwmon_allows_fx608jhr_asus_custom_fan_curve_and_asus_enable_only() {
    let td = tempdir().unwrap();
    let r = td.path();

    // Canonical FX608JHR hwmon8: asus_custom_fan_curve
    let hw8 = "sys/devices/platform/asus-nb-wmi/hwmon/hwmon8";
    mk(r, &format!("{hw8}/name"), "asus_custom_fan_curve\n");
    for ch in [1, 2] {
        mk(r, &format!("{hw8}/pwm{ch}_enable"), "2\n");
        for pt in 1..=8 {
            mk(r, &format!("{hw8}/pwm{ch}_auto_point{pt}_temp"), "40\n");
            mk(r, &format!("{hw8}/pwm{ch}_auto_point{pt}_pwm"), "64\n");
        }
    }
    // Canonical /sys/class/hwmon/hwmon8 symlink
    fs::create_dir_all(r.join("sys/class/hwmon")).unwrap();
    symlink(
        "../../devices/platform/asus-nb-wmi/hwmon/hwmon8",
        r.join("sys/class/hwmon/hwmon8"),
    )
    .unwrap();

    // Canonical FX608JHR hwmon7: asus (only pwm*_enable, no auto points)
    let hw7 = "sys/devices/platform/asus-nb-wmi/hwmon/hwmon7";
    mk(r, &format!("{hw7}/name"), "asus\n");
    mk(r, &format!("{hw7}/pwm1_enable"), "2\n");
    mk(r, &format!("{hw7}/pwm2_enable"), "0\n");
    mk(r, &format!("{hw7}/pwm1_auto_point1_pwm"), "128\n");

    // Non-ASUS platform hwmon: coretemp & acpi_fan
    let core = "sys/devices/platform/coretemp.0/hwmon/hwmon9";
    mk(r, &format!("{core}/name"), "coretemp\n");
    mk(r, &format!("{core}/pwm1_enable"), "2\n");
    mk(r, &format!("{core}/pwm1_auto_point1_pwm"), "50\n");

    let acpi = "sys/devices/platform/PNP0C0B:00/hwmon/hwmon1";
    mk(r, &format!("{acpi}/name"), "acpi_fan\n");
    mk(r, &format!("{acpi}/pwm1_enable"), "2\n");

    // Missing name sibling
    let unnamed = "sys/devices/platform/fake-drv/hwmon/hwmon2";
    mk(r, &format!("{unnamed}/pwm1_enable"), "2\n");

    // Valid via canonical platform path and via /sys/class symlink
    write_batch_at(
        r,
        &[
            (
                "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm1_auto_point1_temp",
                "35",
            ),
            (
                "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm1_auto_point1_pwm",
                "48",
            ),
            (
                "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm1_enable",
                "1",
            ),
            ("/sys/class/hwmon/hwmon8/pwm2_auto_point8_temp", "100"),
            ("/sys/class/hwmon/hwmon8/pwm2_auto_point8_pwm", "255"),
            (
                "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon7/pwm1_enable",
                "2",
            ),
        ],
    )
    .unwrap();

    // asus hwmon allows _enable but rejects _auto_point*
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon7/pwm1_auto_point1_pwm",
        "100",
    );
    // Out-of-range values rejected
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm1_enable",
        "5",
    );
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm1_auto_point1_temp",
        "126",
    );
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm1_auto_point1_pwm",
        "256",
    );
    // Arbitrary platform hwmon devices rejected
    assert_rejected(
        r,
        "/sys/devices/platform/coretemp.0/hwmon/hwmon9/pwm1_enable",
        "1",
    );
    assert_rejected(
        r,
        "/sys/devices/platform/coretemp.0/hwmon/hwmon9/pwm1_auto_point1_pwm",
        "100",
    );
    assert_rejected(
        r,
        "/sys/devices/platform/PNP0C0B:00/hwmon/hwmon1/pwm1_enable",
        "1",
    );
    assert_rejected(
        r,
        "/sys/devices/platform/fake-drv/hwmon/hwmon2/pwm1_enable",
        "1",
    );
    // Symlink inside hwmon8 redirecting pwm2_enable to coretemp must fail
    let _ = fs::remove_file(r.join(hw8).join("pwm2_enable"));
    symlink(
        r.join(core).join("pwm1_enable"),
        r.join(hw8).join("pwm2_enable"),
    )
    .unwrap();
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm2_enable",
        "1",
    );
    // Traversal rejected
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/../../hwmon/hwmon7/../hwmon8/../../../coretemp.0/hwmon/hwmon9/pwm1_enable",
        "1",
    );
}

#[test]
fn platform_profile_class_validates_dir_name_and_required_choices() {
    let td = tempdir().unwrap();
    let r = td.path();

    let pp = "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0";
    mk(r, &format!("{pp}/name"), "asus-wmi\n");
    mk(r, &format!("{pp}/choices"), "quiet balanced performance\n");
    mk(r, &format!("{pp}/profile"), "balanced\n");

    // /sys/class/platform-profile/platform-profile-0 symlink
    fs::create_dir_all(r.join("sys/class/platform-profile")).unwrap();
    symlink(
        "../../devices/platform/asus-nb-wmi/platform-profile/platform-profile-0",
        r.join("sys/class/platform-profile/platform-profile-0"),
    )
    .unwrap();

    // Missing choices sibling -> must reject
    let pp_no_choices = "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-1";
    mk(r, &format!("{pp_no_choices}/profile"), "balanced\n");

    // Non-numeric suffix -> must reject
    let pp_bad = "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-abc";
    mk(
        r,
        &format!("{pp_bad}/choices"),
        "quiet balanced performance\n",
    );
    mk(r, &format!("{pp_bad}/profile"), "balanced\n");

    // Non-ASUS platform driver -> must reject
    let pp_other = "sys/devices/platform/other-drv/platform-profile/platform-profile-0";
    mk(r, &format!("{pp_other}/name"), "other-drv\n");
    mk(
        r,
        &format!("{pp_other}/choices"),
        "quiet balanced performance\n",
    );
    mk(r, &format!("{pp_other}/profile"), "balanced\n");

    // ASUS path whose name sibling is non-ASUS -> must reject
    let pp_badname = "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-2";
    mk(r, &format!("{pp_badname}/name"), "thinkpad_acpi\n");
    mk(
        r,
        &format!("{pp_badname}/choices"),
        "quiet balanced performance\n",
    );
    mk(r, &format!("{pp_badname}/profile"), "balanced\n");

    // Valid writes via canonical path and class symlink
    write_batch_at(
        r,
        &[(
            "/sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/profile",
            "quiet",
        )],
    )
    .unwrap();
    assert!(fs::read_to_string(r.join(pp).join("profile"))
        .unwrap()
        .starts_with("quiet"));

    write_batch_at(
        r,
        &[(
            "/sys/class/platform-profile/platform-profile-0/profile",
            "performance",
        )],
    )
    .unwrap();

    // Reject value not offered by choices
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/profile",
        "low-power",
    );
    // Reject unknown profile
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/profile",
        "turbo",
    );
    // Reject missing choices sibling
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-1/profile",
        "balanced",
    );
    // Reject invalid directory name
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-abc/profile",
        "balanced",
    );
    // Reject non-ASUS platform driver and non-ASUS name sibling
    assert_rejected(
        r,
        "/sys/devices/platform/other-drv/platform-profile/platform-profile-0/profile",
        "balanced",
    );
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-2/profile",
        "balanced",
    );
    // Reject leading zero and .. traversal
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm1_enable",
        "01",
    );
    assert_rejected(
        r,
        "/sys/devices/platform/evil/../asus-nb-wmi/platform-profile/platform-profile-0/profile",
        "balanced",
    );
    // Reject wrong leaf
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/name",
        "balanced",
    );
}

#[test]
fn throttle_thermal_policy_allows_only_0_1_2_on_asus_nb_wmi() {
    let td = tempdir().unwrap();
    let r = td.path();

    let p = "sys/devices/platform/asus-nb-wmi/throttle_thermal_policy";
    mk(r, p, "0\n");
    let other = "sys/devices/platform/other-drv/throttle_thermal_policy";
    mk(r, other, "0\n");

    for ok in ["0", "1", "2"] {
        write_batch_at(
            r,
            &[(
                "/sys/devices/platform/asus-nb-wmi/throttle_thermal_policy",
                ok,
            )],
        )
        .unwrap();
        assert!(fs::read_to_string(r.join(p)).unwrap().starts_with(ok));
    }

    for bad in ["3", "-1", "00", "01", "+1", "balanced", "1 ", "1;2", ""] {
        assert_rejected(
            r,
            "/sys/devices/platform/asus-nb-wmi/throttle_thermal_policy",
            bad,
        );
    }
    assert_rejected(
        r,
        "/sys/devices/platform/other-drv/throttle_thermal_policy",
        "1",
    );

    // Symlink escape on throttle_thermal_policy must be rejected
    let _ = fs::remove_file(r.join(p));
    symlink(r.join(other), r.join(p)).unwrap();
    assert_rejected(
        r,
        "/sys/devices/platform/asus-nb-wmi/throttle_thermal_policy",
        "1",
    );
}

#[test]
fn canonical_armoury_and_acpi_battery_paths_validate_without_lexical_fallback() {
    let td = tempdir().unwrap();
    let r = td.path();

    let virt_attr = "sys/devices/virtual/firmware-attributes/asus-armoury/attributes/gpu_mux_mode";
    mk(r, &format!("{virt_attr}/type"), "enumeration\n");
    mk(r, &format!("{virt_attr}/possible_values"), "0;1\n");
    mk(r, &format!("{virt_attr}/current_value"), "1\n");
    fs::create_dir_all(r.join("sys/class/firmware-attributes")).unwrap();
    symlink(
        "../../devices/virtual/firmware-attributes/asus-armoury",
        r.join("sys/class/firmware-attributes/asus-armoury"),
    )
    .unwrap();

    let bat_real =
        "sys/devices/LNXSYSTM:00/LNXSYBUS:00/PNP0A08:00/device:09/PNP0C0A:03/power_supply/BAT0";
    mk(
        r,
        &format!("{bat_real}/charge_control_end_threshold"),
        "80\n",
    );
    fs::create_dir_all(r.join("sys/class/power_supply")).unwrap();
    symlink(
        "../../devices/LNXSYSTM:00/LNXSYBUS:00/PNP0A08:00/device:09/PNP0C0A:03/power_supply/BAT0",
        r.join("sys/class/power_supply/BAT0"),
    )
    .unwrap();

    assert!(validate_at(
        r,
        "/sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value",
        "0"
    )
    .is_ok());
    assert!(validate_at(
        r,
        "/sys/devices/virtual/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value",
        "0"
    )
    .is_ok());
    assert_rejected(
        r,
        "/sys/devices/virtual/firmware-attributes/asus-armoury/attributes/gpu_mux_mode/current_value",
        "2",
    );

    assert!(validate_at(
        r,
        "/sys/class/power_supply/BAT0/charge_control_end_threshold",
        "75"
    )
    .is_ok());
    assert_rejected(
        r,
        "/sys/class/power_supply/BAT0/charge_control_end_threshold",
        "15",
    );

    // Symlink escape from class/power_supply/BAT0 into non-power_supply path must fail
    let evil = r.join("sys/devices/platform/evil");
    fs::create_dir_all(&evil).unwrap();
    fs::write(evil.join("charge_control_end_threshold"), "80\n").unwrap();
    let _ = fs::remove_file(r.join("sys/class/power_supply/BAT0"));
    symlink(
        "../../devices/platform/evil",
        r.join("sys/class/power_supply/BAT0"),
    )
    .unwrap();
    assert_rejected(
        r,
        "/sys/class/power_supply/BAT0/charge_control_end_threshold",
        "80",
    );
}

#[test]
fn nb_wmi_static_allowlist_fan_boost_and_armoury_readonly_guards() {
    use std::os::unix::fs::PermissionsExt;

    let td = tempdir().unwrap();
    let r = td.path();
    let nb = "sys/devices/platform/asus-nb-wmi";
    for leaf in [
        "panel_od",
        "boot_sound",
        "mcu_powersave",
        "dgpu_disable",
        "gpu_mux_mode",
        "egpu_enable",
        "als_enable",
        "lid_resume",
        "mini_led_mode",
        "fan_boost_mode",
        "charge_mode",
        "egpu_connected",
        "unknown_leaf",
    ] {
        mk(r, &format!("{nb}/{leaf}"), "0\n");
    }
    mk(r, &format!("{nb}/available_mini_led_mode"), "0;2\n");

    for leaf in [
        "panel_od",
        "boot_sound",
        "mcu_powersave",
        "dgpu_disable",
        "gpu_mux_mode",
        "egpu_enable",
        "als_enable",
        "lid_resume",
    ] {
        write_batch_at(r, &[(format!("/{nb}/{leaf}").as_str(), "1")]).unwrap();
        assert_rejected(r, &format!("/{nb}/{leaf}"), "2");
    }

    write_batch_at(r, &[(format!("/{nb}/mini_led_mode").as_str(), "2")]).unwrap();
    assert_rejected(r, &format!("/{nb}/mini_led_mode"), "1");
    assert_rejected(r, &format!("/{nb}/mini_led_mode"), "3");

    for ok in ["0", "1", "2"] {
        write_batch_at(r, &[(format!("/{nb}/fan_boost_mode").as_str(), ok)]).unwrap();
    }
    assert_rejected(r, &format!("/{nb}/fan_boost_mode"), "3");

    // Read-only (0444) fan_boost_mode must also be rejected.
    fs::set_permissions(
        r.join(format!("{nb}/fan_boost_mode")),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    assert_rejected(r, &format!("/{nb}/fan_boost_mode"), "1");
    fs::set_permissions(
        r.join(format!("{nb}/fan_boost_mode")),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();

    // Read-only / unknown leaves are strictly excluded from the static allow-list.
    assert_rejected(r, &format!("/{nb}/charge_mode"), "1");
    assert_rejected(r, &format!("/{nb}/egpu_connected"), "1");
    assert_rejected(r, &format!("/{nb}/unknown_leaf"), "1");

    // Symlink escape on nb-wmi leaf rejected.
    let evil = r.join("sys/devices/platform/evil/panel_od");
    mk(r, "sys/devices/platform/evil/panel_od", "0\n");
    let _ = fs::remove_file(r.join(format!("{nb}/panel_od")));
    symlink(&evil, r.join(format!("{nb}/panel_od"))).unwrap();
    assert_rejected(r, &format!("/{nb}/panel_od"), "1");

    // Read-only (0444) asus-armoury attribute rejected even if possible_values matches.
    let arm_ro = "sys/class/firmware-attributes/asus-armoury/attributes/charge_mode";
    mk(r, &format!("{arm_ro}/type"), "enumeration\n");
    mk(r, &format!("{arm_ro}/possible_values"), " 0 ; 1 ; 2 \n");
    mk(r, &format!("{arm_ro}/current_value"), "0\n");
    fs::set_permissions(
        r.join(format!("{arm_ro}/current_value")),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    assert_rejected(r, &format!("/{arm_ro}/current_value"), "1");

    // Whitespace-padded possible_values accepted on writable asus-armoury attribute.
    let arm_rw = "sys/class/firmware-attributes/asus-armoury/attributes/mini_led_mode";
    mk(r, &format!("{arm_rw}/type"), "enumeration\n");
    mk(r, &format!("{arm_rw}/possible_values"), " 0 ; 1 ; 2 \n");
    mk(r, &format!("{arm_rw}/current_value"), "0\n");
    write_batch_at(r, &[(format!("/{arm_rw}/current_value").as_str(), "2")]).unwrap();

    let _ = fs::set_permissions(
        r.join(format!("{arm_ro}/current_value")),
        fs::Permissions::from_mode(0o644),
    );
}
