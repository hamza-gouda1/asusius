// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use asusius_cli::mcp_server::McpServer;
use asusius_cli::{run_with_sysfs, Cli};
use asusius_core::config::load_hardware_state;
use asusius_core::mcp::{AccessLevel, AgentAccess};
use asusius_core::models::Profile;
use asusius_sys::sysfs::SysfsBackend;
use clap::Parser;
use serde_json::{json, Value};
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn setup_standalone_fx608jhr(root: &Path) {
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
        "80\n",
    );
    mk(
        root,
        "sys/class/power_supply/BAT0/energy_full",
        "75000000\n",
    );
    mk(
        root,
        "sys/class/power_supply/BAT0/energy_full_design",
        "90000000\n",
    );

    let led = "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight";
    mk(root, &format!("{led}/brightness"), "2\n");
    mk(root, &format!("{led}/max_brightness"), "3\n");
    mk(root, &format!("{led}/kbd_rgb_mode"), "0\n");
    mk(root, &format!("{led}/kbd_rgb_state"), "0\n");
    fs::create_dir_all(root.join("sys/class/leds")).unwrap();
    symlink(
        "../../devices/platform/asus-nb-wmi/leds/asus::kbd_backlight",
        root.join("sys/class/leds/asus::kbd_backlight"),
    )
    .unwrap();

    mk(
        root,
        "sys/class/dmi/id/sys_vendor",
        "ASUSTeK COMPUTER INC.\n",
    );
    mk(
        root,
        "sys/class/dmi/id/product_name",
        "ASUS TUF Gaming F16\n",
    );
    mk(root, "sys/class/dmi/id/board_name", "FX608JHR\n");
    mk(
        root,
        "sys/class/firmware-attributes/asus-armoury/attributes/panel_overdrive/type",
        "enumeration\n",
    );
    mk(
        root,
        "sys/class/firmware-attributes/asus-armoury/attributes/panel_overdrive/current_value",
        "1\n",
    );
    mk(
        root,
        "sys/class/firmware-attributes/asus-armoury/attributes/panel_overdrive/possible_values",
        "0;1\n",
    );
}

#[test]
fn hardware_subcommand_and_doctor_report_sysfs_backends_without_asusd() {
    let td = tempdir().unwrap();
    setup_standalone_fx608jhr(td.path());
    let sysfs = SysfsBackend::with_root(td.path());

    let cli = Cli::try_parse_from(["asusius", "hardware", "--json"]).unwrap();
    let (code, out) = run_with_sysfs(cli, sysfs.clone());
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["capabilities"]["profile"]["backend"], "sysfs");
    assert_eq!(v["capabilities"]["fan_curves"]["backend"], "sysfs");
    assert_eq!(v["capabilities"]["battery_threshold"]["backend"], "sysfs");
    assert_eq!(v["capabilities"]["firmware_attributes"]["backend"], "sysfs");
    assert_eq!(
        v["capabilities"]["kbd_rgb"]["backend"],
        "sysfs (asusius-helper)"
    );

    let cli_caps = Cli::try_parse_from(["asusius", "capabilities", "--json"]).unwrap();
    let (code2, out2) = run_with_sysfs(cli_caps, sysfs);
    assert_eq!(code2, 0);
    let v2: Value = serde_json::from_str(&out2).unwrap();
    assert_eq!(v2["profile"]["backend"], "sysfs");
    assert_eq!(v2["fan_curves"]["backend"], "sysfs");
    assert_eq!(v2["kbd_rgb"]["backend"], "sysfs (asusius-helper)");
}

#[test]
fn mcp_read_and_write_tools_work_cleanly_without_asusd() {
    let td = tempdir().unwrap();
    let sys_root = td.path().join("sysroot");
    let cfg_dir = td.path().join("cfg");
    let st_dir = td.path().join("state");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&st_dir).unwrap();
    setup_standalone_fx608jhr(&sys_root);

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let acc = AgentAccess {
        enabled: true,
        level: AccessLevel::ControlBasic,
        standing_grant: Some(asusius_core::mcp::StandingGrant {
            level: AccessLevel::ControlBasic,
            granted_at: now - 10.0,
            expires_at: now + 3600.0,
        }),
        ..Default::default()
    };
    acc.save(&cfg_dir.join("agent.json")).unwrap();

    let sysfs = SysfsBackend::with_root(&sys_root);
    let mut srv = McpServer::with_dirs(sysfs.clone(), &cfg_dir, &st_dir);

    let init = srv
        .handle(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1.0"}
            }
        }))
        .unwrap();
    assert!(init.get("result").is_some(), "init failed: {init}");

    let cap_resp = srv
        .handle(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "get_capabilities", "arguments": {}}
        }))
        .unwrap();
    let cap_text = cap_resp["result"]["content"][0]["text"].as_str().unwrap();
    let caps: Value = serde_json::from_str(cap_text).unwrap();
    assert_eq!(caps["profile"]["available"], true);
    assert_eq!(caps["fan_curves"]["available"], true);
    assert_eq!(caps["battery_threshold"]["available"], true);
    assert_eq!(caps["kbd_rgb"]["available"], true);

    let fan_resp = srv
        .handle(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "get_fan_curves", "arguments": {}}
        }))
        .unwrap();
    let fan_text = fan_resp["result"]["content"][0]["text"].as_str().unwrap();
    let fans: Value = serde_json::from_str(fan_text).unwrap();
    assert_eq!(fans["available"], true);
    assert_eq!(fans["curves"].as_array().unwrap().len(), 2);

    let set_resp = srv
        .handle(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "set_platform_profile",
                "arguments": {"profile": "performance", "dry_run": false}
            }
        }))
        .unwrap();
    assert_eq!(set_resp["result"]["isError"], false);
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Performance);

    assert_eq!(
        load_hardware_state(&st_dir).profile,
        Some(Profile::Performance)
    );
}

#[test]
fn inspect_helper_parity_detects_drift_and_policy_mismatch() {
    let td = tempdir().unwrap();
    let sys_helper = td.path().join("usr-asusius-helper");
    let local_helper = td.path().join("local-asusius-helper");
    let policy = td.path().join("io.github.hamzagouda.asusius.policy");

    fs::write(&sys_helper, b"old-helper-binary").unwrap();
    fs::write(&local_helper, b"new-helper-binary").unwrap();
    fs::write(
        &policy,
        format!(
            "<policyconfig><action id=\"test\"><defaults/><annotate key=\"org.freedesktop.policykit.exec.path\">{}</annotate></action></policyconfig>",
            sys_helper.display()
        ),
    )
    .unwrap();

    let drifted = asusius_cli::inspect_helper_parity(&sys_helper, Some(&local_helper), &policy);
    assert_eq!(drifted["in_sync"], false);
    assert_eq!(drifted["polkit_policy_present"], true);
    assert_eq!(drifted["polkit_policy_matches"], true);
    let fix_cmd = drifted["fix_cmd"].as_str().unwrap();
    assert!(fix_cmd.starts_with("sudo install -Dm755 "));
    assert!(fix_cmd.contains(&local_helper.display().to_string()));
    assert!(fix_cmd.contains(&sys_helper.display().to_string()));

    // Sync binaries and verify in_sync flips to true with no fix_cmd.
    fs::write(&sys_helper, b"new-helper-binary").unwrap();
    let synced = asusius_cli::inspect_helper_parity(&sys_helper, Some(&local_helper), &policy);
    assert_eq!(synced["in_sync"], true);
    assert!(synced["fix_cmd"].is_null());

    // Wrong exec.path in polkit policy is flagged.
    fs::write(
        &policy,
        "<policyconfig><action id=\"test\"><annotate key=\"org.freedesktop.policykit.exec.path\">/opt/wrong-helper</annotate></action></policyconfig>",
    )
    .unwrap();
    let bad_pol = asusius_cli::inspect_helper_parity(&sys_helper, Some(&local_helper), &policy);
    assert_eq!(bad_pol["polkit_policy_present"], true);
    assert_eq!(bad_pol["polkit_policy_matches"], false);
    assert_eq!(bad_pol["polkit_policy_exec_path"], "/opt/wrong-helper");

    // Missing polkit policy is flagged.
    let missing_pol = asusius_cli::inspect_helper_parity(
        &sys_helper,
        Some(&local_helper),
        &td.path().join("missing.policy"),
    );
    assert_eq!(missing_pol["polkit_policy_present"], false);
    assert_eq!(missing_pol["polkit_policy_matches"], false);
}

#[test]
fn attr_cli_list_get_set_handles_readonly_bounds_reboot_and_nb_wmi_fallback() {
    use std::os::unix::fs::PermissionsExt;

    let td = tempdir().unwrap();
    let r = td.path();
    setup_standalone_fx608jhr(r);

    let arm = "sys/class/firmware-attributes/asus-armoury/attributes";
    mk(r, &format!("{arm}/pending_reboot"), "0\n");
    mk(r, &format!("{arm}/boot_sound/type"), "enumeration\n");
    mk(r, &format!("{arm}/boot_sound/possible_values"), "0;1\n");
    mk(r, &format!("{arm}/boot_sound/current_value"), "1\n");

    mk(r, &format!("{arm}/gpu_mux_mode/type"), "enumeration\n");
    mk(r, &format!("{arm}/gpu_mux_mode/possible_values"), "0;1\n");
    mk(r, &format!("{arm}/gpu_mux_mode/current_value"), "1\n");

    mk(r, &format!("{arm}/charge_mode/type"), "enumeration\n");
    mk(r, &format!("{arm}/charge_mode/possible_values"), "0;1;2\n");
    mk(r, &format!("{arm}/charge_mode/current_value"), "0\n");
    fs::set_permissions(
        r.join(format!("{arm}/charge_mode/current_value")),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();

    mk(r, "sys/devices/platform/asus-nb-wmi/als_enable", "1\n");

    let sysfs = SysfsBackend::with_root(r);
    let cli_list = Cli::try_parse_from(["asusius", "attr", "list", "--json"]).unwrap();
    let (code, out) = run_with_sysfs(cli_list, sysfs.clone());
    assert_eq!(code, 0, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["pending_reboot"], false);
    let attrs = v["attributes"].as_array().unwrap();
    assert!(attrs
        .iter()
        .any(|a| a["name"] == "charge_mode" && a["writable"] == false));
    assert!(attrs
        .iter()
        .any(|a| a["name"] == "gpu_mux_mode" && a["requires_reboot"] == true));
    assert!(attrs
        .iter()
        .any(|a| a["name"] == "als_enable" && a["source"] == "asus-nb-wmi"));

    let cli_get =
        Cli::try_parse_from(["asusius", "attr", "get", "gpu_mux_mode", "--json"]).unwrap();
    let (code_g, out_g) = run_with_sysfs(cli_get, sysfs.clone());
    assert_eq!(code_g, 0, "{out_g}");
    let vg: Value = serde_json::from_str(&out_g).unwrap();
    assert_eq!(vg["attribute"]["requires_reboot"], true);

    // Dry run does not mutate.
    let cli_dry = Cli::try_parse_from([
        "asusius",
        "attr",
        "set",
        "boot_sound",
        "0",
        "--dry-run",
        "--json",
    ])
    .unwrap();
    let (code_d, out_d) = run_with_sysfs(cli_dry, sysfs.clone());
    assert_eq!(code_d, 0, "{out_d}");
    assert_eq!(sysfs.get_armoury_attr_i64("boot_sound"), Some(1));

    // Real write on fake root updates sysfs.
    let cli_set =
        Cli::try_parse_from(["asusius", "attr", "set", "boot_sound", "0", "--json"]).unwrap();
    let (code_s, out_s) = run_with_sysfs(cli_set, sysfs.clone());
    assert_eq!(code_s, 0, "{out_s}");
    assert_eq!(sysfs.get_armoury_attr_i64("boot_sound"), Some(0));

    // Read-only and out-of-range writes are rejected.
    let cli_ro = Cli::try_parse_from(["asusius", "attr", "set", "charge_mode", "1"]).unwrap();
    assert_ne!(run_with_sysfs(cli_ro, sysfs.clone()).0, 0);

    let cli_oob = Cli::try_parse_from(["asusius", "attr", "set", "boot_sound", "2"]).unwrap();
    assert_ne!(run_with_sysfs(cli_oob, sysfs.clone()).0, 0);

    // asus-nb-wmi fallback write works.
    let cli_nb =
        Cli::try_parse_from(["asusius", "attr", "set", "als_enable", "0", "--json"]).unwrap();
    let (code_nb, out_nb) = run_with_sysfs(cli_nb, sysfs.clone());
    assert_eq!(code_nb, 0, "{out_nb}");
    assert_eq!(sysfs.get_armoury_attr_i64("als_enable"), Some(0));

    let _ = fs::set_permissions(
        r.join(format!("{arm}/charge_mode/current_value")),
        fs::Permissions::from_mode(0o644),
    );
}

#[test]
fn kbd_idle_power_status_and_dynamic_brightness_cli() {
    let td = tempdir().unwrap();
    let r = td.path();
    setup_standalone_fx608jhr(r);

    // Override max_brightness to 5 to verify dynamic bound validation.
    mk(
        r,
        "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/max_brightness",
        "5\n",
    );
    let sysfs = SysfsBackend::with_root(r);

    // Dynamic brightness accepts 4 (<= 5) and rejects 6 (> 5).
    let cli_bri_ok =
        Cli::try_parse_from(["asusius", "kbd", "brightness", "4", "--dry-run", "--json"]).unwrap();
    assert_eq!(run_with_sysfs(cli_bri_ok, sysfs.clone()).0, 0);
    let cli_bri_bad =
        Cli::try_parse_from(["asusius", "kbd", "brightness", "6", "--dry-run"]).unwrap();
    assert_ne!(run_with_sysfs(cli_bri_bad, sysfs.clone()).0, 0);

    // kbd idle dry-run validates and echoes updated AC/battery brightness settings.
    let cli_idle = Cli::try_parse_from([
        "asusius",
        "kbd",
        "idle",
        "--enable",
        "--ac-timeout",
        "120",
        "--battery-timeout",
        "30",
        "--ac-brightness",
        "3",
        "--battery-brightness",
        "1",
        "--dry-run",
        "--json",
    ])
    .unwrap();
    let (code_i, out_i) = run_with_sysfs(cli_idle, sysfs.clone());
    assert_eq!(code_i, 0, "{out_i}");
    let vi: Value = serde_json::from_str(&out_i).unwrap();
    assert_eq!(vi["kbd_idle"]["enabled"], true);
    assert_eq!(vi["kbd_idle"]["ac_timeout_s"], 120);
    assert_eq!(vi["kbd_idle"]["battery_timeout_s"], 30);
    assert_eq!(vi["kbd_idle"]["ac_brightness"], 3);
    assert_eq!(vi["kbd_idle"]["battery_brightness"], 1);

    // Invalid brightness or conflicting flags rejected.
    let cli_idle_bad = Cli::try_parse_from([
        "asusius",
        "kbd",
        "idle",
        "--ac-brightness",
        "4",
        "--dry-run",
    ])
    .unwrap();
    assert_ne!(run_with_sysfs(cli_idle_bad, sysfs.clone()).0, 0);

    let cli_idle_conflict =
        Cli::try_parse_from(["asusius", "kbd", "idle", "--enable", "--disable"]).unwrap();
    assert_ne!(run_with_sysfs(cli_idle_conflict, sysfs.clone()).0, 0);

    // kbd power dry-run and real fake-root write.
    let cli_pwr_dry = Cli::try_parse_from([
        "asusius",
        "kbd",
        "power",
        "--boot",
        "true",
        "--awake",
        "true",
        "--sleep",
        "false",
        "--shutdown",
        "false",
        "--dry-run",
        "--json",
    ])
    .unwrap();
    let (code_pd, out_pd) = run_with_sysfs(cli_pwr_dry, sysfs.clone());
    assert_eq!(code_pd, 0, "{out_pd}");
    let vpd: Value = serde_json::from_str(&out_pd).unwrap();
    assert_eq!(vpd["raw"], "1 1 1 0 0");

    // Enriched kbd status includes idle, power_state, and hidraw_aura keys.
    let cli_st = Cli::try_parse_from(["asusius", "kbd", "status", "--json"]).unwrap();
    let (code_st, out_st) = run_with_sysfs(cli_st, sysfs);
    assert_eq!(code_st, 0, "{out_st}");
    let vst: Value = serde_json::from_str(&out_st).unwrap();
    assert!(vst.get("idle").is_some());
    assert!(vst.get("power_state").is_some());
    assert_eq!(vst["hidraw_aura"], false);
}

#[test]
fn standalone_battery_diagnostics_warn_on_unset_limit_and_root_only_node() {
    use asusius_cli::check_standalone_battery_diagnostics;
    use asusius_core::config::update_hardware_state;

    let td = tempdir().unwrap();
    let st_dir = td.path().join("state");
    let sys_root = td.path().join("sysroot");
    fs::create_dir_all(&st_dir).unwrap();
    mk(
        &sys_root,
        "etc/asusd/asusd.ron",
        "(\n    charge_control_end_threshold: 80,\n)\n",
    );

    // 1. asusd active -> no standalone warnings.
    assert!(check_standalone_battery_diagnostics(true, &st_dir, &sys_root, false).is_empty());

    // 2. asusd inactive + battery_limit None + asusd.ron 80 -> warning with exact CLI command.
    let w1 = check_standalone_battery_diagnostics(false, &st_dir, &sys_root, true);
    assert_eq!(w1.len(), 1, "{w1:?}");
    assert!(w1[0].contains("battery_limit: None") && w1[0].contains("asusius battery limit 80"));

    // 3. asusd inactive + battery_limit Some(80) + root-only threshold -> privilege warning.
    update_hardware_state(&st_dir, |st| {
        st.battery_limit = Some(80);
    })
    .unwrap();
    let w2 = check_standalone_battery_diagnostics(false, &st_dir, &sys_root, false);
    assert_eq!(w2.len(), 1, "{w2:?}");
    assert!(w2[0].contains("root-only") && w2[0].contains("99-asusius.rules"));

    // 4. asusd inactive + battery_limit Some(80) + writable threshold -> clean.
    assert!(check_standalone_battery_diagnostics(false, &st_dir, &sys_root, true).is_empty());
}
