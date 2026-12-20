// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use asusius_core::models::{Capability, FanCurve, KbdEffect, Profile};
use asusius_sys::dbus::{asusd_is_running, select_control_backend, MockDbusTransport, ASUSD_BUS};
use asusius_sys::sysfs::{populate_fake_world_root, ProfileSource, SysfsBackend};
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

#[test]
fn profile_source_prefers_acpi_then_platform_profile_class_then_throttle_thermal_policy() {
    let td1 = tempdir().unwrap();
    mk(
        td1.path(),
        "sys/firmware/acpi/platform_profile",
        "balanced\n",
    );
    mk(
        td1.path(),
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance\n",
    );
    mk(
        td1.path(),
        "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/profile",
        "quiet\n",
    );
    mk(
        td1.path(),
        "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/choices",
        "quiet balanced performance\n",
    );
    mk(
        td1.path(),
        "sys/devices/platform/asus-nb-wmi/throttle_thermal_policy",
        "1\n",
    );
    let s1 = SysfsBackend::with_root(td1.path());
    assert!(matches!(
        s1.profile_source(),
        Some(ProfileSource::AcpiPlatformProfile { .. })
    ));
    assert_eq!(s1.get_profile().unwrap(), Profile::Balanced);

    // Linux 6.12+/7.0 layout (no /sys/firmware/acpi/platform_profile)
    let td2 = tempdir().unwrap();
    mk(
        td2.path(),
        "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/name",
        "asus-wmi\n",
    );
    mk(
        td2.path(),
        "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/profile",
        "balanced\n",
    );
    mk(
        td2.path(),
        "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/choices",
        "quiet balanced performance\n",
    );
    mk(
        td2.path(),
        "sys/devices/platform/asus-nb-wmi/throttle_thermal_policy",
        "0\n",
    );
    let s2 = SysfsBackend::with_root(td2.path());
    assert!(matches!(
        s2.profile_source(),
        Some(ProfileSource::PlatformProfileClass { .. })
    ));
    assert!(s2.probe()[&Capability::Profile].available);
    assert_eq!(
        s2.profile_write_pair(Profile::Performance).unwrap(),
        (
            "/sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/profile".into(),
            "performance".into()
        )
    );
    s2.set_profile(Profile::Quiet).unwrap();
    assert_eq!(s2.get_profile().unwrap(), Profile::Quiet);

    // Legacy fallback: throttle_thermal_policy only
    let td3 = tempdir().unwrap();
    mk(
        td3.path(),
        "sys/devices/platform/asus-nb-wmi/throttle_thermal_policy",
        "0\n",
    );
    let s3 = SysfsBackend::with_root(td3.path());
    assert!(matches!(
        s3.profile_source(),
        Some(ProfileSource::ThrottleThermalPolicy { .. })
    ));
    assert!(s3.probe()[&Capability::Profile].available);
    assert_eq!(s3.get_profile().unwrap(), Profile::Balanced);
    assert_eq!(
        s3.profile_write_pair(Profile::Performance).unwrap(),
        (
            "/sys/devices/platform/asus-nb-wmi/throttle_thermal_policy".into(),
            "1".into()
        )
    );
    s3.set_profile(Profile::Quiet).unwrap();
    assert_eq!(s3.get_profile().unwrap(), Profile::Quiet);
    assert_eq!(
        fs::read_to_string(
            td3.path()
                .join("sys/devices/platform/asus-nb-wmi/throttle_thermal_policy")
        )
        .unwrap()
        .trim(),
        "2"
    );
}

#[test]
fn platform_fan_curve_write_pairs_use_canonical_path_and_put_enable_last() {
    let td = tempdir().unwrap();
    let r = td.path();
    let hw8 = "sys/devices/platform/asus-nb-wmi/hwmon/hwmon8";
    mk(r, &format!("{hw8}/name"), "asus_custom_fan_curve\n");
    for ch in [1, 2] {
        mk(r, &format!("{hw8}/pwm{ch}_enable"), "2\n");
        for pt in 1..=8 {
            mk(r, &format!("{hw8}/pwm{ch}_auto_point{pt}_temp"), "40\n");
            mk(r, &format!("{hw8}/pwm{ch}_auto_point{pt}_pwm"), "60\n");
        }
    }
    fs::create_dir_all(r.join("sys/class/hwmon")).unwrap();
    symlink(
        "../../devices/platform/asus-nb-wmi/hwmon/hwmon8",
        r.join("sys/class/hwmon/hwmon8"),
    )
    .unwrap();

    let sysfs = SysfsBackend::with_root(r);
    assert!(sysfs.probe()[&Capability::FanCurves].available);

    let curve = FanCurve::from_lists(
        "cpu",
        &[30, 40, 50, 60, 70, 80, 90, 100],
        &[20, 40, 70, 110, 150, 190, 225, 255],
        true,
    )
    .unwrap();
    let pairs = sysfs.fan_curve_write_pairs(&curve).unwrap();
    assert_eq!(pairs.len(), 17);
    assert_eq!(
        pairs[0].0,
        "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm1_auto_point1_temp"
    );
    assert_eq!(
        pairs.last().unwrap(),
        &(
            "/sys/devices/platform/asus-nb-wmi/hwmon/hwmon8/pwm1_enable".into(),
            "1".into()
        )
    );
    sysfs.set_fan_curve(&curve).unwrap();
    let read_back = sysfs.get_fan_curves().unwrap();
    let cpu = read_back.iter().find(|c| c.fan == "cpu").unwrap();
    assert_eq!(cpu, &curve);

    sysfs.reset_fan_curves().unwrap();
    let after_reset = sysfs.get_fan_curves().unwrap();
    assert!(after_reset.iter().all(|c| !c.enabled));
}

#[test]
fn tuf_kbd_rgb_and_armoury_bounds_work_via_direct_sysfs() {
    let td = tempdir().unwrap();
    let r = td.path();
    let led_real = "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight";
    mk(r, &format!("{led_real}/brightness"), "2\n");
    mk(r, &format!("{led_real}/max_brightness"), "3\n");
    mk(r, &format!("{led_real}/kbd_rgb_mode"), "0\n");
    mk(r, &format!("{led_real}/kbd_rgb_state"), "0\n");
    fs::create_dir_all(r.join("sys/class/leds")).unwrap();
    symlink(
        "../../devices/platform/asus-nb-wmi/leds/asus::kbd_backlight",
        r.join("sys/class/leds/asus::kbd_backlight"),
    )
    .unwrap();

    populate_fake_world_root(r).unwrap();
    let sysfs = SysfsBackend::with_root(r);
    assert!(sysfs.probe()[&Capability::KbdRgb].available);

    let (bri_path, bri_val) = sysfs.kbd_brightness_write_pair(3).unwrap();
    assert_eq!(
        bri_path,
        "/sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/brightness"
    );
    assert_eq!(bri_val, "3");

    let fx = KbdEffect {
        mode: 0,
        zone: 0,
        colour1: [158, 42, 71],
        colour2: [0, 0, 0],
        speed: 1,
        direction: 0,
    };
    sysfs.set_kbd_effect_sysfs(&fx, true).unwrap();
    assert_eq!(
        fs::read_to_string(r.join(led_real).join("kbd_rgb_mode"))
            .unwrap()
            .trim(),
        "1 0 158 42 71 1"
    );
    sysfs.set_kbd_rgb_state_sysfs("1 1 1 0 1").unwrap();
    assert!(sysfs.kbd_rgb_state_write_pair("1 1 2 0 1").is_err());

    // Armoury bounds enforcement
    assert!(sysfs.set_attribute("gpu_mux_mode", 0).is_ok());
    assert_eq!(sysfs.get_gpu_mux_mode(), Some(0));
    assert!(sysfs.set_attribute("gpu_mux_mode", 2).is_err());
    assert!(sysfs.set_attribute("charge_mode", 2).is_ok());
    assert!(sysfs.set_attribute("charge_mode", 3).is_err());
}

#[tokio::test]
async fn backend_selection_priority_prefers_sysfs_then_optional_asusd_then_ppd() {
    assert_eq!(select_control_backend(true, true, true), Some("sysfs"));
    assert_eq!(select_control_backend(true, false, false), Some("sysfs"));
    assert_eq!(
        select_control_backend(false, true, true),
        Some("asusd (optional)")
    );
    assert_eq!(select_control_backend(false, false, true), Some("ppd"));
    assert_eq!(select_control_backend(false, false, false), None);

    let mock = MockDbusTransport::default();
    mock.owners.lock().unwrap().insert(ASUSD_BUS.into(), false);
    assert!(!asusd_is_running(&mock).await);
    mock.owners.lock().unwrap().insert(ASUSD_BUS.into(), true);
    assert_eq!(
        asusd_is_running(&mock).await,
        !asusius_core::config::asusd_disabled_by_env()
    );
}
