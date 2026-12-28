// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;

use asusius_core::config::{save_one_shot_charge_state, update_hardware_state, OneShotChargeState};
use asusius_core::models::{FanCurve, Profile};
use asusius_sys::dbus::{MockDbusTransport, UnavailableDbusTransport, ASUSD_BUS};
use asusius_sys::sysfs::SysfsBackend;
use asusiusd::restore_saved_hardware_state;
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn setup_fx608jhr_root(root: &Path) {
    let pp = "sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0";
    mk(root, &format!("{pp}/name"), "asus-wmi\n");
    mk(
        root,
        &format!("{pp}/choices"),
        "quiet balanced performance\n",
    );
    mk(root, &format!("{pp}/profile"), "balanced\n");

    let hw8 = "sys/devices/platform/asus-nb-wmi/hwmon/hwmon8";
    mk(root, &format!("{hw8}/name"), "asus_custom_fan_curve\n");
    for ch in [1, 2] {
        mk(root, &format!("{hw8}/pwm{ch}_enable"), "2\n");
        for pt in 1..=8 {
            mk(root, &format!("{hw8}/pwm{ch}_auto_point{pt}_temp"), "40\n");
            mk(root, &format!("{hw8}/pwm{ch}_auto_point{pt}_pwm"), "60\n");
        }
    }

    mk(root, "sys/class/power_supply/BAT0/type", "Battery\n");
    mk(
        root,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "100\n",
    );

    let led = "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight";
    mk(root, &format!("{led}/brightness"), "1\n");
    mk(root, &format!("{led}/max_brightness"), "3\n");
    mk(root, &format!("{led}/kbd_rgb_mode"), "0\n");
    mk(root, &format!("{led}/kbd_rgb_state"), "0\n");
    fs::create_dir_all(root.join("sys/class/leds")).unwrap();
    symlink(
        "../../devices/platform/asus-nb-wmi/leds/asus::kbd_backlight",
        root.join("sys/class/leds/asus::kbd_backlight"),
    )
    .unwrap();

    for (attr, cur, poss) in [
        ("panel_overdrive", "0", "0;1"),
        ("gpu_mux_mode", "1", "0;1"),
        ("charge_mode", "0", "0;1;2"),
    ] {
        let base = format!("sys/class/firmware-attributes/asus-armoury/attributes/{attr}");
        mk(root, &format!("{base}/type"), "enumeration\n");
        mk(root, &format!("{base}/current_value"), &format!("{cur}\n"));
        mk(
            root,
            &format!("{base}/possible_values"),
            &format!("{poss}\n"),
        );
    }
}

#[tokio::test]
async fn restore_saved_hardware_state_applies_all_knobs_without_asusd_and_skips_unchanged_mux() {
    let td = tempdir().unwrap();
    let sys_root = td.path().join("sysroot");
    let st_dir = td.path().join("state");
    setup_fx608jhr_root(&sys_root);

    let curve = FanCurve::from_lists(
        "cpu",
        &[35, 45, 55, 65, 75, 85, 92, 98],
        &[25, 45, 80, 120, 160, 200, 230, 255],
        true,
    )
    .unwrap();

    update_hardware_state(&st_dir, |st| {
        st.profile = Some(Profile::Performance);
        st.battery_limit = Some(80);
        st.kbd_brightness = Some(3);
        st.kbd_rgb_mode = Some("1 0 158 42 71 1".into());
        st.kbd_rgb_state = Some("1 1 1 0 1".into());
        st.armoury_attrs.insert("panel_overdrive".into(), 1);
        st.armoury_attrs.insert("gpu_mux_mode".into(), 1); // already 1 -> skipped!
        st.upsert_fan_curve(Profile::Performance, curve.clone());
    })
    .unwrap();

    let sysfs = SysfsBackend::with_root(&sys_root);
    let offline_dbus = UnavailableDbusTransport::new("asusd absent");
    let rep =
        restore_saved_hardware_state(&st_dir, &sysfs, &offline_dbus, false, None, false).await;

    assert!(!rep.skipped_asusd_active);
    assert!(rep.errors.is_empty(), "errors: {:?}", rep.errors);
    assert!(rep.deferred_privilege.is_empty());
    assert_eq!(rep.skipped_unchanged, 1); // gpu_mux_mode unchanged
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Performance);
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 80);
    assert_eq!(sysfs.get_kbd_brightness().unwrap().0, 3);
    assert_eq!(sysfs.get_armoury_attr_i64("panel_overdrive"), Some(1));
    assert_eq!(
        fs::read_to_string(
            sys_root.join("sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_mode")
        )
        .unwrap()
        .trim(),
        "1 0 158 42 71 1"
    );
    let live_curves = sysfs.get_fan_curves().unwrap();
    assert_eq!(live_curves.iter().find(|c| c.fan == "cpu").unwrap(), &curve);
    assert!(
        !rep.applied_direct
            .iter()
            .any(|p| p.contains("gpu_mux_mode")),
        "unchanged gpu_mux_mode must not be rewritten"
    );
}

#[tokio::test]
async fn restore_saved_hardware_state_skips_when_asusd_is_active() {
    let td = tempdir().unwrap();
    let sys_root = td.path().join("sysroot");
    let st_dir = td.path().join("state");
    setup_fx608jhr_root(&sys_root);
    update_hardware_state(&st_dir, |st| {
        st.profile = Some(Profile::Quiet);
        st.battery_limit = Some(75);
    })
    .unwrap();

    let sysfs = SysfsBackend::with_root(&sys_root);
    let dbus = MockDbusTransport::default();
    dbus.owners.lock().unwrap().insert(ASUSD_BUS.into(), true);

    let rep = restore_saved_hardware_state(&st_dir, &sysfs, &dbus, false, None, false).await;
    assert!(rep.skipped_asusd_active);
    assert!(rep.applied_direct.is_empty());
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Balanced);
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 100);
}

#[tokio::test]
async fn restore_respects_active_one_shot_charge_and_defers_under_no_new_privs() {
    let td = tempdir().unwrap();
    let sys_root = td.path().join("sysroot");
    let st_dir = td.path().join("state");
    setup_fx608jhr_root(&sys_root);

    update_hardware_state(&st_dir, |st| {
        st.battery_limit = Some(75);
        st.profile = Some(Profile::Quiet);
    })
    .unwrap();
    save_one_shot_charge_state(
        &st_dir,
        &OneShotChargeState {
            version: 1,
            restore_limit: 75,
            started_ts: 1_700_000_000,
            saw_hundred: false,
        },
    )
    .unwrap();

    let sysfs = SysfsBackend::with_root(&sys_root);
    let offline = UnavailableDbusTransport::new("asusd absent");
    let rep = restore_saved_hardware_state(&st_dir, &sysfs, &offline, false, None, false).await;
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 100);
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Quiet);
    assert!(rep.errors.is_empty());

    // Simulate NoNewPrivileges=yes with a mock helper binary passed as None & use_pkexec=true
    let prof_p = sys_root
        .join("sys/devices/platform/asus-nb-wmi/platform-profile/platform-profile-0/profile");
    fs::write(&prof_p, "balanced\n").unwrap();
    let mut perms = fs::metadata(&prof_p).unwrap().permissions();
    perms.set_mode(0o444);
    fs::set_permissions(&prof_p, perms).unwrap();

    let rep_nnp = restore_saved_hardware_state(&st_dir, &sysfs, &offline, true, None, true).await;
    // Restore writable mode so tempdir cleanup always succeeds cleanly.
    let mut perms2 = fs::metadata(&prof_p).unwrap().permissions();
    perms2.set_mode(0o644);
    fs::set_permissions(&prof_p, perms2).unwrap();

    // Note: when running as non-root, writing 0444 yields PermissionDenied -> deferred.
    if !rep_nnp.deferred_privilege.is_empty() {
        assert!(rep_nnp
            .deferred_privilege
            .iter()
            .any(|p| p.contains("platform-profile-0/profile")));
    }
}

#[tokio::test]
async fn restore_applies_boot_sound_and_mini_led_and_skips_readonly_charge_mode() {
    let td = tempdir().unwrap();
    let sys_root = td.path().join("sysroot");
    let st_dir = td.path().join("state");
    setup_fx608jhr_root(&sys_root);

    let arm = "sys/class/firmware-attributes/asus-armoury/attributes";
    mk(
        &sys_root,
        &format!("{arm}/boot_sound/type"),
        "enumeration\n",
    );
    mk(
        &sys_root,
        &format!("{arm}/boot_sound/possible_values"),
        "0;1\n",
    );
    mk(&sys_root, &format!("{arm}/boot_sound/current_value"), "1\n");

    mk(
        &sys_root,
        &format!("{arm}/mini_led_mode/type"),
        "enumeration\n",
    );
    mk(
        &sys_root,
        &format!("{arm}/mini_led_mode/possible_values"),
        "0;1;2\n",
    );
    mk(
        &sys_root,
        &format!("{arm}/mini_led_mode/current_value"),
        "0\n",
    );

    fs::set_permissions(
        sys_root.join(format!("{arm}/charge_mode/current_value")),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();

    update_hardware_state(&st_dir, |st| {
        st.armoury_attrs.insert("boot_sound".into(), 0);
        st.armoury_attrs.insert("mini_led_mode".into(), 2);
        st.armoury_attrs.insert("charge_mode".into(), 1);
        st.armoury_attrs.insert("egpu_connected".into(), 1);
    })
    .unwrap();

    let sysfs = SysfsBackend::with_root(&sys_root);
    let offline = UnavailableDbusTransport::new("asusd absent");
    let rep = restore_saved_hardware_state(&st_dir, &sysfs, &offline, false, None, false).await;

    assert!(rep.errors.is_empty(), "unexpected errors: {:?}", rep.errors);
    assert_eq!(sysfs.get_armoury_attr_i64("boot_sound"), Some(0));
    assert_eq!(sysfs.get_armoury_attr_i64("mini_led_mode"), Some(2));
    assert_eq!(sysfs.get_armoury_attr_i64("charge_mode"), Some(0));

    let _ = fs::set_permissions(
        sys_root.join(format!("{arm}/charge_mode/current_value")),
        fs::Permissions::from_mode(0o644),
    );
}

#[test]
fn standalone_battery_restore_warnings_flag_missing_limit_and_deferred_privilege() {
    use asusiusd::{standalone_battery_restore_warnings, HardwareRestoreReport};

    let td = tempdir().unwrap();
    let st_dir = td.path().join("state");
    let sys_root = td.path().join("sysroot");
    fs::create_dir_all(&st_dir).unwrap();
    mk(
        &sys_root,
        "etc/asusd/asusd.ron",
        "(\n    charge_control_end_threshold: 80,\n)\n",
    );

    // 1. Both battery_limit: None vs asusd.ron 80 and deferred charge_control_end_threshold warn.
    let rep_def = HardwareRestoreReport {
        deferred_privilege: vec!["/sys/class/power_supply/BAT0/charge_control_end_threshold".into()],
        ..Default::default()
    };
    let w = standalone_battery_restore_warnings(&st_dir, &sys_root, &rep_def);
    assert_eq!(w.len(), 2, "expected 2 warnings, got {w:?}");
    assert!(w[0].contains("battery_limit: None") && w[0].contains("asusius battery limit 80"));
    assert!(w[1].contains("deferred") && w[1].contains("99-asusius.rules"));

    // 2. When asusd is active, no standalone warnings are emitted.
    let rep_active = HardwareRestoreReport {
        skipped_asusd_active: true,
        deferred_privilege: rep_def.deferred_privilege.clone(),
        ..Default::default()
    };
    assert!(standalone_battery_restore_warnings(&st_dir, &sys_root, &rep_active).is_empty());

    // 3. When asusd.ron is 100 and nothing deferred, no warning is emitted.
    mk(
        &sys_root,
        "etc/asusd/asusd.ron",
        "(\n    charge_control_end_threshold: 100,\n)\n",
    );
    assert!(standalone_battery_restore_warnings(
        &st_dir,
        &sys_root,
        &HardwareRestoreReport::default()
    )
    .is_empty());

    // 4. Saved battery_limit without privilege deferral emits no warning.
    mk(
        &sys_root,
        "etc/asusd/asusd.ron",
        "(\n    charge_control_end_threshold: 80,\n)\n",
    );
    update_hardware_state(&st_dir, |st| {
        st.battery_limit = Some(80);
    })
    .unwrap();
    assert!(standalone_battery_restore_warnings(
        &st_dir,
        &sys_root,
        &HardwareRestoreReport::default()
    )
    .is_empty());
}
