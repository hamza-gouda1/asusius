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

#[test]
fn native_sysfs_gpu_mode_switching_and_d3cold_read() {
    use asusius_core::models::{GpuAction, GpuBackend, GpuMode};
    use asusius_core::AsusiusError;

    let td = tempdir().unwrap();
    let r = td.path();
    let empty_sysfs = SysfsBackend::with_simulated_root(r).unwrap();
    assert!(!empty_sysfs.has_gpu_mode_control());
    assert!(matches!(
        empty_sysfs.get_gpu_status().unwrap_err(),
        AsusiusError::BackendUnavailable(_)
    ));

    let arm = "sys/class/firmware-attributes/asus-armoury/attributes";
    mk(r, &format!("{arm}/gpu_mux_mode/type"), "enumeration\n");
    mk(r, &format!("{arm}/gpu_mux_mode/possible_values"), "0;1\n");
    mk(r, &format!("{arm}/gpu_mux_mode/current_value"), "1\n");
    mk(r, &format!("{arm}/dgpu_disable/type"), "enumeration\n");
    mk(r, &format!("{arm}/dgpu_disable/possible_values"), "0;1\n");
    mk(r, &format!("{arm}/dgpu_disable/current_value"), "0\n");
    mk(r, "sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n");
    mk(r, "sys/bus/pci/devices/0000:01:00.0/class", "0x030000\n");
    mk(
        r,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "suspended\n",
    );

    let sysfs = SysfsBackend::with_simulated_root(r).unwrap();
    assert!(sysfs.has_gpu_mode_control());
    let st = sysfs.get_gpu_status().unwrap();
    assert_eq!(st.backend, GpuBackend::Sysfs);
    assert_eq!(st.mode, GpuMode::Hybrid);
    assert_eq!(st.dgpu_power.as_deref(), Some("suspended"));
    assert_eq!(
        st.supported,
        vec![GpuMode::Integrated, GpuMode::Hybrid, GpuMode::AsusMuxDgpu]
    );

    // No-op when already in target mode
    assert_eq!(
        sysfs.set_gpu_mode(GpuMode::Hybrid).unwrap(),
        GpuAction::Nothing
    );

    // Unsupported cardwire-only mode rejected cleanly
    assert!(matches!(
        sysfs.set_gpu_mode(GpuMode::Smart).unwrap_err(),
        AsusiusError::Validation(_)
    ));

    // Hybrid -> Dedicated MUX (single-attribute write)
    let mux_pairs = sysfs.gpu_mode_write_pairs(GpuMode::AsusMuxDgpu).unwrap();
    assert_eq!(mux_pairs.len(), 1);
    assert!(mux_pairs[0].0.ends_with("gpu_mux_mode/current_value"));
    assert_eq!(
        sysfs.set_gpu_mode(GpuMode::AsusMuxDgpu).unwrap(),
        GpuAction::Reboot
    );
    assert_eq!(sysfs.get_gpu_status().unwrap().mode, GpuMode::AsusMuxDgpu);

    // Direct Dedicated MUX -> Integrated is blocked and leaves firmware attributes untouched
    assert!(matches!(
        sysfs.set_gpu_mode(GpuMode::Integrated).unwrap_err(),
        AsusiusError::Validation(_)
    ));
    assert_eq!(sysfs.get_gpu_mux_mode(), Some(0));
    assert_eq!(sysfs.get_dgpu_disable(), Some(0));

    // Step 1: Dedicated MUX -> Hybrid
    let hyb_from_mux = sysfs.gpu_mode_write_pairs(GpuMode::Hybrid).unwrap();
    assert_eq!(hyb_from_mux.len(), 1);
    assert!(hyb_from_mux[0].0.ends_with("gpu_mux_mode/current_value"));
    assert_eq!(
        sysfs.set_gpu_mode(GpuMode::Hybrid).unwrap(),
        GpuAction::Reboot
    );
    assert_eq!(sysfs.get_gpu_mux_mode(), Some(1));
    assert_eq!(sysfs.get_dgpu_disable(), Some(0));

    // Step 2: Hybrid -> Integrated
    let int_pairs = sysfs.gpu_mode_write_pairs(GpuMode::Integrated).unwrap();
    assert_eq!(int_pairs.len(), 1);
    assert!(int_pairs[0].0.ends_with("dgpu_disable/current_value"));
    assert_eq!(
        sysfs.set_gpu_mode(GpuMode::Integrated).unwrap(),
        GpuAction::Reboot
    );
    assert_eq!(sysfs.get_gpu_mux_mode(), Some(1));
    assert_eq!(sysfs.get_dgpu_disable(), Some(1));
    assert_eq!(sysfs.get_gpu_status().unwrap().mode, GpuMode::Integrated);

    // Direct Integrated -> Dedicated MUX is blocked and leaves firmware attributes untouched
    assert!(matches!(
        sysfs.set_gpu_mode(GpuMode::AsusMuxDgpu).unwrap_err(),
        AsusiusError::Validation(_)
    ));
    assert_eq!(sysfs.get_gpu_mux_mode(), Some(1));
    assert_eq!(sysfs.get_dgpu_disable(), Some(1));

    // Step 1: Integrated -> Hybrid
    assert_eq!(
        sysfs.set_gpu_mode(GpuMode::Hybrid).unwrap(),
        GpuAction::Reboot
    );
    assert_eq!(sysfs.get_dgpu_disable(), Some(0));
    assert_eq!(sysfs.get_gpu_mux_mode(), Some(1));
    assert_eq!(sysfs.get_gpu_status().unwrap().mode, GpuMode::Hybrid);

    // Step 2: Hybrid -> Dedicated MUX
    assert_eq!(
        sysfs.set_gpu_mode(GpuMode::AsusMuxDgpu).unwrap(),
        GpuAction::Reboot
    );
    assert_eq!(sysfs.get_gpu_mux_mode(), Some(0));
    assert_eq!(sysfs.get_dgpu_disable(), Some(0));
}

#[test]
fn read_dgpu_runtime_power_ignores_nvidia_audio_function() {
    use asusius_sys::sysfs::read_dgpu_runtime_power_under;

    let td = tempdir().unwrap();
    let r = td.path();
    let pci = r.join("sys/bus/pci/devices");

    // Only NVIDIA HD Audio function (0x040300) present — must be ignored
    mk(r, "sys/bus/pci/devices/0000:00:01.0/vendor", "0x10de\n");
    mk(r, "sys/bus/pci/devices/0000:00:01.0/class", "0x040300\n");
    mk(
        r,
        "sys/bus/pci/devices/0000:00:01.0/power/runtime_status",
        "active\n",
    );
    assert_eq!(read_dgpu_runtime_power_under(&pci), None);

    // Add real NVIDIA display controller (0x030000) — must return its status, not audio's
    mk(r, "sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n");
    mk(r, "sys/bus/pci/devices/0000:01:00.0/class", "0x030000\n");
    mk(
        r,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "suspended\n",
    );
    assert_eq!(
        read_dgpu_runtime_power_under(&pci).as_deref(),
        Some("suspended")
    );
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

#[test]
fn armoury_readonly_and_whitespace_possible_values_and_nb_wmi_fallbacks() {
    use std::os::unix::fs::PermissionsExt;

    let td = tempdir().unwrap();
    let r = td.path();
    let arm = "sys/class/firmware-attributes/asus-armoury/attributes";
    mk(r, &format!("{arm}/charge_mode/type"), "enumeration\n");
    mk(
        r,
        &format!("{arm}/charge_mode/possible_values"),
        " 0 ; 1 ; 2 \n",
    );
    mk(r, &format!("{arm}/charge_mode/current_value"), "0\n");
    fs::set_permissions(
        r.join(format!("{arm}/charge_mode/current_value")),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();

    mk(r, &format!("{arm}/mini_led_mode/type"), "enumeration\n");
    mk(
        r,
        &format!("{arm}/mini_led_mode/possible_values"),
        " 0 ; 1 ; 2 \n",
    );
    mk(r, &format!("{arm}/mini_led_mode/current_value"), "1\n");

    mk(r, "sys/devices/platform/asus-nb-wmi/panel_od", "0\n");
    mk(r, "sys/devices/platform/asus-nb-wmi/boot_sound", "1\n");
    mk(r, "sys/devices/platform/asus-nb-wmi/als_enable", "1\n");
    mk(r, "sys/devices/platform/asus-nb-wmi/lid_resume", "0\n");
    mk(r, "sys/devices/platform/asus-nb-wmi/fan_boost_mode", "0\n");

    let sysfs = SysfsBackend::with_root(r);
    let attrs = sysfs.get_attributes().unwrap();

    let cm = attrs.iter().find(|a| a.name == "charge_mode").unwrap();
    assert!(!cm.writable);
    assert_eq!(cm.possible_values, vec!["0", "1", "2"]);
    assert_eq!(cm.source, "asus-armoury");
    assert!(sysfs.set_attribute("charge_mode", 1).is_err());

    let ml = attrs.iter().find(|a| a.name == "mini_led_mode").unwrap();
    assert!(ml.writable);
    assert_eq!(ml.possible_values, vec!["0", "1", "2"]);
    sysfs.set_attribute("mini_led_mode", 2).unwrap();
    assert_eq!(sysfs.get_armoury_attr_i64("mini_led_mode"), Some(2));

    // Verified asus-nb-wmi fallbacks (including panel_overdrive -> panel_od)
    let od = attrs.iter().find(|a| a.name == "panel_overdrive").unwrap();
    assert_eq!(od.source, "asus-nb-wmi");
    assert!(od.writable);
    let (od_path, od_val) = sysfs.armoury_attr_write_pair("panel_overdrive", 1).unwrap();
    assert_eq!(od_path, "/sys/devices/platform/asus-nb-wmi/panel_od");
    assert_eq!(od_val, "1");
    sysfs.set_attribute("panel_overdrive", 1).unwrap();
    assert_eq!(sysfs.get_armoury_attr_i64("panel_overdrive"), Some(1));

    sysfs.set_attribute("boot_sound", 0).unwrap();
    assert_eq!(sysfs.get_armoury_attr_i64("boot_sound"), Some(0));
    assert!(attrs.iter().any(|a| a.name == "als_enable"));
    assert!(attrs.iter().any(|a| a.name == "lid_resume"));

    // fan_boost_mode profile fallback
    assert!(matches!(
        sysfs.profile_source(),
        Some(ProfileSource::FanBoostMode { .. })
    ));
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Balanced);
    sysfs.set_profile(Profile::Performance).unwrap();
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Performance);

    // Pure asus-nb-wmi mini_led_mode honours available_mini_led_mode
    let td2 = tempdir().unwrap();
    let r2 = td2.path();
    mk(r2, "sys/devices/platform/asus-nb-wmi/mini_led_mode", "0\n");
    mk(
        r2,
        "sys/devices/platform/asus-nb-wmi/available_mini_led_mode",
        "0 2\n",
    );
    let sysfs2 = SysfsBackend::with_root(r2);
    assert!(sysfs2.probe()[&Capability::FirmwareAttributes].available);
    assert!(sysfs2.set_attribute("mini_led_mode", 2).is_ok());
    assert!(sysfs2.set_attribute("mini_led_mode", 1).is_err());

    // Restore writable mode on charge_mode for clean tempdir teardown
    let _ = fs::set_permissions(
        r.join(format!("{arm}/charge_mode/current_value")),
        fs::Permissions::from_mode(0o644),
    );
}

#[test]
fn hidraw_aura_discovery_excludes_lamparray_19b6_and_writes_packets() {
    use asusius_core::models::KbdPowerZoneState;
    use asusius_sys::hid::{AsusHidKind, AURA_REPORT_LEN};

    let td = tempdir().unwrap();
    let r = td.path();

    // hidraw0: ASUS USB HID Aura (0B05:1970, usage page 0xFF31, Output report 0x5A)
    mk(
        r,
        "sys/class/hidraw/hidraw0/device/uevent",
        "HID_ID=0003:00000B05:00001970\nHID_NAME=ASUSTeK ROG Aura\nHID_PHYS=usb-0000:00:14.0/input0\n",
    );
    fs::write(
        r.join("sys/class/hidraw/hidraw0/device/report_descriptor"),
        [0x06, 0x31, 0xFF, 0x85, 0x5A, 0x91, 0x02],
    )
    .unwrap();
    mk(r, "dev/hidraw0", "");

    // hidraw1: I2C LampArray (0B05:19B6, usage page 0x0059) — must NOT be classified as Aura
    mk(
        r,
        "sys/class/hidraw/hidraw1/device/uevent",
        "HID_ID=0018:00000B05:000019B6\nHID_NAME=ASUSTeK ITE5570\nHID_PHYS=i2c-ITE5570:00\n",
    );
    fs::write(
        r.join("sys/class/hidraw/hidraw1/device/report_descriptor"),
        [0x05, 0x59, 0x85, 0x01, 0xB1, 0x02],
    )
    .unwrap();
    mk(r, "dev/hidraw1", "");

    let sysfs = SysfsBackend::with_root(r);
    let devs = sysfs.discover_asus_hid_devices();
    assert_eq!(devs.len(), 2);

    let d0 = devs.iter().find(|d| d.hidraw_name == "hidraw0").unwrap();
    assert_eq!(d0.kind, AsusHidKind::Aura);
    assert_eq!(d0.aura_report_id, Some(0x5A));
    assert!(d0.writable);

    let d1 = devs.iter().find(|d| d.hidraw_name == "hidraw1").unwrap();
    assert_eq!(d1.kind, AsusHidKind::LampArray);
    assert_eq!(d1.aura_report_id, None);

    // Capability::KbdRgb is available via hidraw even without kbd_rgb_mode sysfs
    assert!(!sysfs.has_kbd_rgb_sysfs());
    assert!(sysfs.has_hid_aura());
    assert!(sysfs.is_hid_aura_writable());
    let cap = &sysfs.probe()[&Capability::KbdRgb];
    assert!(cap.available);
    assert!(cap.reason.contains("hidraw"));

    // Effect write (save=true emits 0xB3, 0xB5, 0xB4)
    let eff = KbdEffect {
        mode: 1,
        zone: 0,
        colour1: [158, 42, 71],
        colour2: [0, 0, 0],
        speed: 1,
        direction: 0,
    };
    sysfs.set_kbd_effect_hid(&eff, true).unwrap();
    let eff_bytes = fs::read(r.join("dev/hidraw0")).unwrap();
    assert_eq!(eff_bytes.len(), AURA_REPORT_LEN * 3);
    assert_eq!(&eff_bytes[0..2], &[0x5A, 0xB3]);
    assert_eq!(
        &eff_bytes[AURA_REPORT_LEN..AURA_REPORT_LEN + 2],
        &[0x5A, 0xB5]
    );
    assert_eq!(
        &eff_bytes[2 * AURA_REPORT_LEN..2 * AURA_REPORT_LEN + 2],
        &[0x5A, 0xB4]
    );

    // Brightness write uses discovered report ID (0x5A)
    fs::write(r.join("dev/hidraw0"), []).unwrap();
    sysfs.set_kbd_brightness_hid(2).unwrap();
    let bri_bytes = fs::read(r.join("dev/hidraw0")).unwrap();
    assert_eq!(&bri_bytes[..5], &[0x5A, 0xBA, 0xC5, 0xC4, 2]);

    // Power-state write
    fs::write(r.join("dev/hidraw0"), []).unwrap();
    sysfs
        .set_kbd_power_states_hid(&[KbdPowerZoneState {
            zone: 0,
            boot: true,
            awake: true,
            sleep: false,
            shutdown: true,
        }])
        .unwrap();
    let pwr_bytes = fs::read(r.join("dev/hidraw0")).unwrap();
    assert_eq!(&pwr_bytes[..4], &[0x5A, 0xBD, 0x01, 0x02 | 0x08 | 0x80]);

    // When only LampArray 19B6 is present, KbdRgb stays unavailable
    let td2 = tempdir().unwrap();
    let r2 = td2.path();
    mk(
        r2,
        "sys/class/hidraw/hidraw1/device/uevent",
        "HID_ID=0018:00000B05:000019B6\nHID_NAME=ASUSTeK ITE5570\n",
    );
    fs::write(
        r2.join("sys/class/hidraw/hidraw1/device/report_descriptor"),
        [0x05, 0x59, 0x85, 0x01, 0xB1, 0x02],
    )
    .unwrap();
    let s2 = SysfsBackend::with_root(r2);
    assert!(!s2.has_hid_aura());
    assert!(!s2.probe()[&Capability::KbdRgb].available);
}

#[test]
fn parse_and_read_asusd_ron_charge_limit_handles_valid_and_invalid_values() {
    use asusius_sys::sysfs::{parse_asusd_ron_charge_limit, read_asusd_ron_charge_limit};

    assert_eq!(
        parse_asusd_ron_charge_limit(
            "(\n    charge_control_end_threshold: 80,\n    base_charge_control_end_threshold: 80,\n)"
        ),
        Some(80)
    );
    assert_eq!(
        parse_asusd_ron_charge_limit("(\n    charge_control_end_threshold: 100,\n)"),
        Some(100)
    );
    assert_eq!(
        parse_asusd_ron_charge_limit("(\n    base_charge_control_end_threshold: 80,\n)"),
        None
    );
    assert_eq!(
        parse_asusd_ron_charge_limit("(\n    charge_control_end_threshold: 10,\n)"),
        None
    );
    assert_eq!(
        parse_asusd_ron_charge_limit("(\n    charge_control_end_threshold: 105,\n)"),
        None
    );

    let td = tempdir().unwrap();
    mk(
        td.path(),
        "etc/asusd/asusd.ron",
        "(\n    charge_control_end_threshold: 75,\n)\n",
    );
    assert_eq!(read_asusd_ron_charge_limit(td.path()), Some(75));
    assert_eq!(
        read_asusd_ron_charge_limit(&td.path().join("missing")),
        None
    );
}
