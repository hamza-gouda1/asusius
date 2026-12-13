// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::path::Path;

use asusius_core::models::{Capability, GpuAction, GpuMode, KbdEffect, Profile};
use asusius_sys::dbus::{
    aura_mode_from_dbus, direction_to_name, parse_introspect_nodes, speed_to_name, DbusTransport,
    MockDbusTransport, ASUSD_BUS,
};
use asusius_sys::sysfs::{populate_fake_world_root, SysfsBackend};
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn setup_tree() -> tempfile::TempDir {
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
    mk(r, &format!("{a}/default_value"), "45\n");
    mk(r, &format!("{a}/scalar_increment"), "5\n");
    mk(r, &format!("{a}/current_value"), "45\n");
    mk(r, &format!("{a}/display_name"), "CPU PL1\n");

    let mux = "sys/class/firmware-attributes/asus-armoury/attributes/gpu_mux_mode";
    mk(r, &format!("{mux}/type"), "enumeration\n");
    mk(r, &format!("{mux}/possible_values"), "0;1\n");
    mk(r, &format!("{mux}/current_value"), "1\n");

    mk(r, "sys/class/power_supply/AC0/type", "Mains\n");
    mk(r, "sys/class/power_supply/AC0/online", "1\n");
    mk(r, "sys/class/power_supply/BAT0/type", "Battery\n");
    mk(r, "sys/class/power_supply/BAT0/status", "Not charging\n");
    mk(r, "sys/class/power_supply/BAT0/capacity", "80\n");
    mk(r, "sys/class/power_supply/BAT0/energy_full", "81000000\n");
    mk(
        r,
        "sys/class/power_supply/BAT0/energy_full_design",
        "90000000\n",
    );
    mk(r, "sys/class/power_supply/BAT0/cycle_count", "25\n");
    mk(r, "sys/class/power_supply/BAT0/power_now", "12500000\n");
    mk(
        r,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "80\n",
    );

    mk(r, "sys/class/leds/asus::kbd_backlight/brightness", "2\n");
    mk(
        r,
        "sys/class/leds/asus::kbd_backlight/max_brightness",
        "3\n",
    );

    mk(r, "sys/class/hwmon/hwmon1/name", "coretemp\n");
    mk(r, "sys/class/hwmon/hwmon1/temp1_input", "54000\n");
    mk(r, "sys/class/hwmon/hwmon2/name", "asus\n");
    mk(r, "sys/class/hwmon/hwmon2/fan1_input", "2400\n");
    mk(r, "sys/class/hwmon/hwmon2/fan1_label", "cpu_fan\n");
    mk(r, "sys/class/hwmon/hwmon3/name", "asus_custom_fan_curve\n");
    mk(r, "sys/class/hwmon/hwmon3/pwm1_enable", "1\n");
    for pt in 1..=8 {
        mk(
            r,
            &format!("sys/class/hwmon/hwmon3/pwm1_auto_point{pt}_temp"),
            &(20 + pt * 10).to_string(),
        );
        mk(
            r,
            &format!("sys/class/hwmon/hwmon3/pwm1_auto_point{pt}_pwm"),
            &(pt * 30).to_string(),
        );
    }

    mk(
        r,
        "sys/devices/system/cpu/cpufreq/policy0/energy_performance_preference",
        "balance_performance\n",
    );
    mk(r, "sys/devices/system/cpu/intel_pstate/no_turbo", "0\n");

    mk(r, "sys/class/dmi/id/sys_vendor", "ASUSTeK COMPUTER INC.\n");
    mk(r, "sys/class/dmi/id/board_name", "FX608JHR\n");
    mk(r, "sys/class/dmi/id/product_serial", "SECRET_SERIAL_123\n");

    mk(r, "sys/bus/pci/devices/0000:00:02.0/class", "0x030000\n");
    mk(r, "sys/bus/pci/devices/0000:00:02.0/vendor", "0x8086\n");
    mk(r, "sys/bus/pci/devices/0000:00:02.0/device", "0xa78b\n");
    mk(
        r,
        "sys/bus/pci/devices/0000:00:02.0/power/runtime_status",
        "active\n",
    );
    mk(r, "sys/bus/pci/devices/0000:01:00.0/class", "0x030200\n");
    mk(r, "sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n");
    mk(r, "sys/bus/pci/devices/0000:01:00.0/device", "0x2dd8\n");
    mk(
        r,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "suspended\n",
    );
    mk(
        r,
        "sys/bus/pci/devices/0000:01:00.0/power_state",
        "D3cold\n",
    );
    dir
}

#[test]
fn sysfs_probe_and_reads_match_fake_tree() {
    let dir = setup_tree();
    let sys = SysfsBackend::with_root(dir.path());
    assert!(sys.is_fake());
    let caps = sys.probe();
    assert!(caps[&Capability::Profile].available);
    assert!(caps[&Capability::PowerLimits].available);
    assert!(caps[&Capability::BatteryThreshold].available);
    assert!(caps[&Capability::BatteryHealth].available);
    assert!(caps[&Capability::KbdBrightness].available);
    assert!(caps[&Capability::FanCurves].available);
    assert_eq!(sys.get_profile().unwrap(), Profile::Balanced);
    assert_eq!(sys.on_ac(), Some(true));
    assert_eq!(sys.get_battery_threshold().unwrap(), 80);
    assert_eq!(
        sys.get_battery_health().unwrap().wear_percent().unwrap(),
        10.0
    );
    assert_eq!(sys.get_kbd_brightness().unwrap(), (2, 3));
    assert_eq!(sys.read_cpu_temp_c(), Some(54.0));
    assert_eq!(sys.read_fan_rpms().get("cpu_fan"), Some(&2400));
    assert_eq!(sys.get_fan_curves().unwrap().len(), 1);
    assert_eq!(sys.get_cpu_epp().as_deref(), Some("balance_performance"));
    assert_eq!(sys.get_turbo_boost(), Some(true));

    let dmi = sys.read_dmi_safe();
    assert_eq!(dmi.board_name, "FX608JHR");
    assert_eq!(sys.display_devices().len(), 2);
}

#[test]
fn sysfs_writes_validate_bounds_and_update_files() {
    let dir = setup_tree();
    let sys = SysfsBackend::with_root(dir.path());

    sys.set_profile(Profile::Quiet).unwrap();
    assert_eq!(sys.get_profile().unwrap(), Profile::Quiet);

    sys.set_limit("ppt_pl1_spl", 60).unwrap();
    assert!(sys.set_limit("ppt_pl1_spl", 62).is_err());
    assert!(sys.set_limit("BAD!", 40).is_err());

    sys.set_battery_threshold(75).unwrap();
    assert!(sys.set_battery_threshold(10).is_err());

    sys.set_kbd_brightness(1).unwrap();
    assert!(sys.set_kbd_brightness(4).is_err());

    sys.set_cpu_epp("power").unwrap();
    assert_eq!(sys.get_cpu_epp().as_deref(), Some("power"));

    sys.set_turbo_boost(false).unwrap();
    assert_eq!(sys.get_turbo_boost(), Some(false));
}

#[test]
fn sysfs_reports_unbounded_power_limits_unavailable() {
    let dir = tempdir().unwrap();
    let a = "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl";
    mk(dir.path(), &format!("{a}/type"), "integer\n");
    mk(dir.path(), &format!("{a}/min_value"), "-1\n");
    mk(dir.path(), &format!("{a}/max_value"), "-1\n");
    let sys = SysfsBackend::with_root(dir.path());
    let caps = sys.probe();
    assert!(!caps[&Capability::PowerLimits].available);
}

#[test]
fn dbus_helpers_and_introspect_doctype_sanitization() {
    assert_eq!(aura_mode_from_dbus(9), 10);
    assert_eq!(aura_mode_from_dbus(0), 0);
    assert_eq!(speed_to_name(0), "Low");
    assert_eq!(speed_to_name(1), "Med");
    assert_eq!(speed_to_name(2), "High");
    assert_eq!(speed_to_name(0xE1), "Low");
    assert_eq!(speed_to_name(0xEB), "Med");
    assert_eq!(speed_to_name(0xF5), "High");
    assert_eq!(direction_to_name(0), "Right");
    assert_eq!(direction_to_name(3), "Down");
    assert_eq!(direction_to_name(99), "Right");

    let good_xml = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
        "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
        <node><node name="all"/><node name="kbd_0"/></node>"#;
    assert_eq!(
        parse_introspect_nodes(good_xml).unwrap(),
        vec!["all", "kbd_0"]
    );

    let evil_xml = r#"<!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><node/>"#;
    assert!(parse_introspect_nodes(evil_xml).is_err());
}

#[tokio::test]
async fn mock_dbus_transport_handles_profile_gpu_battery_and_aura() {
    let mock = MockDbusTransport::default();
    assert!(mock.name_has_owner(ASUSD_BUS).await.unwrap());
    mock.set_profile(Profile::Performance).await.unwrap();
    assert_eq!(mock.get_profile().await.unwrap().0, Profile::Performance);

    mock.set_battery_threshold(85).await.unwrap();
    assert_eq!(mock.get_battery_threshold().await.unwrap(), 85);
    assert!(mock.set_battery_threshold(15).await.is_err());

    let act = mock.set_gpu_mode(GpuMode::AsusMuxDgpu).await.unwrap();
    assert_eq!(act, GpuAction::Reboot);
    let st = mock.get_gpu_status().await.unwrap();
    assert_eq!(st.pending_mode, Some(GpuMode::AsusMuxDgpu));

    let fx = KbdEffect {
        mode: 0,
        zone: 0,
        colour1: [142, 42, 68],
        colour2: [0, 0, 0],
        speed: 1,
        direction: 0,
    };
    mock.set_kbd_effect(&fx).await.unwrap();
    assert_eq!(mock.kbd_effects.lock().unwrap().len(), 1);
    assert!(!mock.is_metered().await.unwrap());
}

#[test]
fn qa2_simulated_root_refuses_host_slash_and_populates_fx608jhr_fixture() {
    assert!(
        SysfsBackend::with_simulated_root("/").is_err(),
        "simulated backend must refuse host /"
    );
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    populate_fake_world_root(&sys_dir).unwrap();
    let backend = SysfsBackend::with_simulated_root(&sys_dir).unwrap();
    assert!(backend.is_fake());
    assert_eq!(backend.get_profile().unwrap(), Profile::Balanced);
    assert_eq!(backend.get_battery_threshold().unwrap(), 80);
    assert_eq!(backend.get_kbd_brightness().unwrap(), (3, 3));
    backend.set_battery_threshold(75).unwrap();
    assert_eq!(backend.get_battery_threshold().unwrap(), 75);
}

#[test]
fn c9_battery_distinguishes_charge_ah_from_energy_wh_and_rejects_mismatched_pairs() {
    use asusius_core::analytics::{summarize_samples, DgpuEvidence, PowerSample};
    use asusius_core::BatteryCapacityUnit;

    // 1) Wh battery with energy_now at 50% gives half current-hours vs full-hours.
    let td_wh = tempdir().unwrap();
    mk(
        td_wh.path(),
        "sys/class/power_supply/BAT0/type",
        "Battery\n",
    );
    mk(td_wh.path(), "sys/class/power_supply/BAT0/capacity", "50\n");
    mk(
        td_wh.path(),
        "sys/class/power_supply/BAT0/energy_full",
        "80000000\n",
    );
    mk(
        td_wh.path(),
        "sys/class/power_supply/BAT0/energy_full_design",
        "90000000\n",
    );
    mk(
        td_wh.path(),
        "sys/class/power_supply/BAT0/energy_now",
        "40000000\n",
    );
    let sys_wh = SysfsBackend::with_root(td_wh.path());
    let summary_wh = sys_wh.read_battery_health_summary();
    assert_eq!(summary_wh.capacity_unit, BatteryCapacityUnit::Wh);
    assert_eq!(summary_wh.energy_full_wh, Some(80.0));
    assert_eq!(summary_wh.energy_now_wh, Some(40.0));
    assert_eq!(summary_wh.full_energy_wh_if_wh(), Some(80.0));
    assert_eq!(summary_wh.current_energy_wh_if_wh(), Some(40.0));

    let samples = vec![PowerSample {
        ts: 100.0,
        on_ac: false,
        on_ac_unknown: false,
        battery_pct: Some(50.0),
        watts: Some(20.0),
        energy_full_uwh: Some(80_000_000),
        energy_full_design_uwh: Some(90_000_000),
        cycle_count: Some(10),
        profile: Some("balanced".into()),
        scenario: None,
        dgpu_active: false,
        dgpu_evidence: DgpuEvidence::ConfirmedD3Cold,
    }];
    let est = summarize_samples(
        &samples,
        summary_wh.current_energy_wh_if_wh(),
        summary_wh.full_energy_wh_if_wh(),
    );
    let p_est = est
        .screen_on_estimates
        .iter()
        .find(|e| e.workload == "Profile: balanced")
        .unwrap();
    assert_eq!(p_est.estimated_hours_at_current, Some(2.0));
    assert_eq!(p_est.estimated_hours_from_full, Some(4.0));

    // 2) Charge-only Ah battery reports Ah, keeps health/wear, and refuses Wh runtime division.
    let td_ah = tempdir().unwrap();
    mk(
        td_ah.path(),
        "sys/class/power_supply/BAT0/type",
        "Battery\n",
    );
    mk(td_ah.path(), "sys/class/power_supply/BAT0/capacity", "80\n");
    mk(
        td_ah.path(),
        "sys/class/power_supply/BAT0/charge_full",
        "4500000\n",
    );
    mk(
        td_ah.path(),
        "sys/class/power_supply/BAT0/charge_full_design",
        "5000000\n",
    );
    let sys_ah = SysfsBackend::with_root(td_ah.path());
    let summary_ah = sys_ah.read_battery_health_summary();
    assert_eq!(summary_ah.capacity_unit, BatteryCapacityUnit::Ah);
    assert_eq!(summary_ah.health_pct, Some(90.0));
    assert_eq!(summary_ah.wear_pct, Some(10.0));
    assert_eq!(summary_ah.energy_full_wh, Some(4.5));
    assert_eq!(summary_ah.energy_now_wh, None);
    assert_eq!(summary_ah.full_energy_wh_if_wh(), None);
    assert_eq!(summary_ah.current_energy_wh_if_wh(), None);

    // 3) Mixed energy_full + charge_full_design must never compute bogus 1500% health!
    let td_mix = tempdir().unwrap();
    mk(
        td_mix.path(),
        "sys/class/power_supply/BAT0/type",
        "Battery\n",
    );
    mk(
        td_mix.path(),
        "sys/class/power_supply/BAT0/energy_full",
        "80000000\n",
    );
    mk(
        td_mix.path(),
        "sys/class/power_supply/BAT0/charge_full_design",
        "5000000\n",
    );
    let sys_mix = SysfsBackend::with_root(td_mix.path());
    assert!(sys_mix.get_battery_health().is_err());
    let summary_mix = sys_mix.read_battery_health_summary();
    assert_eq!(summary_mix.health_pct, None);
    assert_eq!(summary_mix.wear_pct, None);
}

#[test]
fn d4_parse_and_format_partial_helper_batch_error_reports_changed_and_failed_targets() {
    use asusius_sys::sysfs::{format_partial_helper_error, parse_helper_batch_error};

    let raw = "asusius-helper: write failed: batch write partial/failed: written=[/sys/class/power_supply/BAT0/charge_control_end_threshold] failed=[/sys/class/leds/asus::kbd_backlight/brightness=simulated EIO] skipped=[/sys/firmware/acpi/platform_profile]";
    let parsed = parse_helper_batch_error(raw).unwrap();
    assert_eq!(
        parsed.written,
        vec!["/sys/class/power_supply/BAT0/charge_control_end_threshold"]
    );
    assert_eq!(
        parsed.failed,
        vec![(
            "/sys/class/leds/asus::kbd_backlight/brightness".to_string(),
            "simulated EIO".to_string()
        )]
    );
    assert_eq!(parsed.skipped, vec!["/sys/firmware/acpi/platform_profile"]);

    let msg = format_partial_helper_error(raw);
    assert!(msg.starts_with("Partial hardware update:"), "{msg}");
    assert!(msg.contains("changed: /sys/class/power_supply/BAT0/charge_control_end_threshold"));
    assert!(msg.contains("failed: /sys/class/leds/asus::kbd_backlight/brightness (simulated EIO)"));
    assert!(msg.contains("unapplied: /sys/firmware/acpi/platform_profile"));
}

#[test]
fn e1_resolve_helper_bin_handles_explicit_env_compile_time_nix_and_candidates() {
    use asusius_sys::sysfs::resolve_helper_bin_in;

    let td = tempdir().unwrap();
    let explicit = td.path().join("explicit-helper");
    let env_bin = td.path().join("env-helper");
    let compile_bin = td.path().join("compile-helper");
    let nix_prefix = td.path().join("nix/store/hash-asusius");
    let nix_exe = nix_prefix.join("bin/asusius");
    let nix_libexec = nix_prefix.join("libexec/asusius-helper");
    let cand_bin = td.path().join("arch/asusius-helper");

    fs::create_dir_all(nix_exe.parent().unwrap()).unwrap();
    fs::create_dir_all(nix_libexec.parent().unwrap()).unwrap();
    fs::create_dir_all(cand_bin.parent().unwrap()).unwrap();
    fs::write(&compile_bin, "").unwrap();
    fs::write(&nix_libexec, "").unwrap();
    fs::write(&cand_bin, "").unwrap();

    let cand_str = cand_bin.to_string_lossy().to_string();
    let missing_cand = td.path().join("missing/asusius-helper");
    let missing_str = missing_cand.to_string_lossy().to_string();

    // 1. Explicit wins over everything.
    assert_eq!(
        resolve_helper_bin_in(
            Some(&explicit),
            Some(env_bin.to_str().unwrap()),
            Some(compile_bin.to_str().unwrap()),
            Some(&nix_exe),
            &[&cand_str],
        ),
        explicit
    );

    // 2. Runtime env wins over compile-time and sibling/candidates.
    assert_eq!(
        resolve_helper_bin_in(
            None,
            Some(env_bin.to_str().unwrap()),
            Some(compile_bin.to_str().unwrap()),
            Some(&nix_exe),
            &[&cand_str],
        ),
        env_bin
    );

    // 3. Existing compile-time override wins over sibling/candidates.
    assert_eq!(
        resolve_helper_bin_in(
            None,
            Some("   "),
            Some(compile_bin.to_str().unwrap()),
            Some(&nix_exe),
            &[&cand_str],
        ),
        compile_bin
    );

    // 4. Nix sibling ../libexec/asusius-helper wins over candidates when compile-time path doesn't exist.
    let nonexistent_compile = td.path().join("nonexistent-compile-helper");
    assert_eq!(
        resolve_helper_bin_in(
            None,
            None,
            Some(nonexistent_compile.to_str().unwrap()),
            Some(&nix_exe),
            &[&cand_str],
        ),
        nix_libexec
    );

    // 5. Existing candidate wins when no sibling exists.
    assert_eq!(
        resolve_helper_bin_in(
            None,
            None,
            None,
            Some(td.path().join("plain/bin/asusius").as_path()),
            &[&missing_str, &cand_str],
        ),
        cand_bin
    );

    // 6. When nothing exists on disk, falls back to compile-time override if given, else default path.
    assert_eq!(
        resolve_helper_bin_in(
            None,
            None,
            Some(nonexistent_compile.to_str().unwrap()),
            None,
            &[&missing_str],
        ),
        nonexistent_compile
    );
    assert_eq!(
        resolve_helper_bin_in(None, None, None, None, &[&missing_str]),
        Path::new("/usr/libexec/asusius-helper")
    );
}
