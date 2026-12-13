// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::sync::Mutex;

use asusius_cli::{run_with_sysfs, Cli};
use asusius_sys::sysfs::SysfsBackend;
use clap::{CommandFactory, Parser};
use serde_json::Value;
use tempfile::TempDir;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn setup_fake_env() -> (TempDir, std::sync::MutexGuard<'static, ()>) {
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new().unwrap();
    let r = dir.path();

    let cfg = r.join("xdg_config");
    let st = r.join("xdg_state");
    let cache = r.join("xdg_cache");
    fs::create_dir_all(&cfg).unwrap();
    fs::create_dir_all(&st).unwrap();
    fs::create_dir_all(&cache).unwrap();
    std::env::set_var("XDG_CONFIG_HOME", &cfg);
    std::env::set_var("XDG_STATE_HOME", &st);
    std::env::set_var("XDG_CACHE_HOME", &cache);

    // Minimal ASUS TUF fake sysfs tree
    let apci = r.join("sys/firmware/acpi");
    fs::create_dir_all(&apci).unwrap();
    fs::write(apci.join("platform_profile"), "balanced\n").unwrap();
    fs::write(
        apci.join("platform_profile_choices"),
        "quiet balanced performance\n",
    )
    .unwrap();

    let arm = r.join("sys/class/firmware-attributes/asus-armoury/attributes");
    fs::create_dir_all(arm.join("ppt_pl1_spl")).unwrap();
    fs::write(arm.join("ppt_pl1_spl/type"), "integer\n").unwrap();
    fs::write(arm.join("ppt_pl1_spl/current_value"), "45\n").unwrap();
    fs::write(arm.join("ppt_pl1_spl/default_value"), "45\n").unwrap();
    fs::write(arm.join("ppt_pl1_spl/min_value"), "15\n").unwrap();
    fs::write(arm.join("ppt_pl1_spl/max_value"), "115\n").unwrap();
    fs::write(arm.join("ppt_pl1_spl/scalar_increment"), "1\n").unwrap();
    fs::write(arm.join("ppt_pl1_spl/display_name"), "CPU PL1 SPL\n").unwrap();

    let bat = r.join("sys/class/power_supply/BAT0");
    fs::create_dir_all(&bat).unwrap();
    fs::write(bat.join("capacity"), "78\n").unwrap();
    fs::write(bat.join("status"), "Discharging\n").unwrap();
    fs::write(bat.join("power_now"), "14500000\n").unwrap();
    fs::write(bat.join("charge_control_end_threshold"), "80\n").unwrap();

    let led = r.join("sys/class/leds/asus::kbd_backlight");
    fs::create_dir_all(&led).unwrap();
    fs::write(led.join("brightness"), "2\n").unwrap();
    fs::write(led.join("max_brightness"), "3\n").unwrap();

    let dmi = r.join("sys/class/dmi/id");
    fs::create_dir_all(&dmi).unwrap();
    fs::write(dmi.join("sys_vendor"), "ASUSTeK COMPUTER INC.\n").unwrap();
    fs::write(dmi.join("product_name"), "ASUS TUF Gaming F16 FX608JHR\n").unwrap();
    fs::write(dmi.join("board_name"), "FX608JHR\n").unwrap();
    fs::write(dmi.join("bios_version"), "FX608JHR.312\n").unwrap();

    fs::create_dir_all(r.join("etc/apt")).unwrap();

    (dir, guard)
}

#[test]
fn help_exposes_all_f532e93_subcommands() {
    let mut cmd = Cli::command();
    let help = cmd.render_long_help().to_string();
    for expected in [
        "status",
        "telemetry",
        "limits",
        "limit",
        "capabilities",
        "doctor",
        "profile",
        "battery",
        "culprits",
        "scenarios",
        "analytics",
        "watch",
        "daemon",
        "automation",
        "kbd",
        "agent",
        "services",
        "updates",
        "mcp",
    ] {
        assert!(
            help.contains(expected),
            "CLI --help missing subcommand '{expected}'"
        );
    }
}

#[test]
fn human_outputs_contain_zero_raw_rust_debug_artifacts() {
    let (dir, _g) = setup_fake_env();
    let sysfs = SysfsBackend::with_root(dir.path());
    let cmds: &[&[&str]] = &[
        &["asusius", "status"],
        &["asusius", "telemetry"],
        &["asusius", "limits"],
        &["asusius", "doctor"],
        &["asusius", "culprits"],
        &["asusius", "analytics"],
        &["asusius", "scenarios", "list"],
        &["asusius", "kbd", "status"],
        &["asusius", "agent", "status"],
        &["asusius", "daemon", "status"],
    ];
    for argv in cmds {
        let cli = Cli::try_parse_from(*argv).unwrap();
        let (code, out) = run_with_sysfs(cli, sysfs.clone());
        assert_eq!(code, 0, "cmd failed {:?}: {out}", argv);
        for leak in ["Some(", "None", "Number(", "String(", "Object {"] {
            assert!(
                !out.contains(leak),
                "human stdout for {:?} leaked Debug token '{leak}':\n{out}",
                argv
            );
        }
    }
}

#[test]
fn limit_set_validates_clamps_and_honors_dry_run() {
    let (dir, _g) = setup_fake_env();
    let sysfs = SysfsBackend::with_root(dir.path());

    // Out of bounds rejected
    let c_bad = Cli::try_parse_from(["asusius", "limit", "set", "ppt_pl1_spl", "999"]).unwrap();
    let (code, _) = run_with_sysfs(c_bad, sysfs.clone());
    assert_ne!(code, 0);

    // Dry run doesn't mutate sysfs
    let c_dry = Cli::try_parse_from([
        "asusius",
        "--json",
        "limit",
        "set",
        "ppt_pl1_spl",
        "65",
        "--dry-run",
    ])
    .unwrap();
    let (code, out) = run_with_sysfs(c_dry, sysfs.clone());
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["value"], 65);
    assert_eq!(sysfs.get_limits().unwrap()[0].current, Some(45));

    // Clamp & write
    let c_clamp = Cli::try_parse_from([
        "asusius",
        "--json",
        "limit",
        "set",
        "ppt_pl1_spl",
        "999",
        "--clamp",
    ])
    .unwrap();
    let (code, out) = run_with_sysfs(c_clamp, sysfs.clone());
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["value"], 115);
    assert_eq!(v["clamped"], true);
    assert_eq!(sysfs.get_limits().unwrap()[0].current, Some(115));
}

#[test]
fn automation_kbd_and_daemon_lifecycle_work_end_to_end() {
    let (dir, _g) = setup_fake_env();
    let sysfs = SysfsBackend::with_root(dir.path());

    // Automation add, list, enable/disable, test, remove
    for argv in [
        &[
            "asusius",
            "automation",
            "add",
            "--name",
            "Quiet Battery",
            "--when",
            "battery",
            "--do",
            "profile=quiet",
        ][..],
        &["asusius", "automation", "list", "--json"],
        &[
            "asusius",
            "automation",
            "test",
            "--state",
            "ac=0,battery=40",
            "--json",
        ],
        &["asusius", "automation", "disable", "quiet-battery"],
        &["asusius", "automation", "enable", "quiet-battery"],
        &["asusius", "automation", "add-preset", "silent-battery"],
        &["asusius", "automation", "log"],
        &["asusius", "automation", "remove", "quiet-battery"],
    ] {
        let cli = Cli::try_parse_from(argv).unwrap();
        let (code, out) = run_with_sysfs(cli, sysfs.clone());
        assert_eq!(code, 0, "automation cmd {:?} failed: {out}", argv);
    }

    // Kbd brightness, moods, effects, hw
    for argv in [
        &["asusius", "kbd", "brightness", "1"][..],
        &["asusius", "kbd", "mood", "list", "--json"],
        &["asusius", "kbd", "mood", "bordeaux-atelier", "--json"],
        &[
            "asusius",
            "kbd",
            "effect",
            "profile",
            "--notifications",
            "on",
        ],
        &[
            "asusius",
            "kbd",
            "hw",
            "breathe",
            "--colour",
            "#9e2a47",
            "--dry-run",
        ],
        &["asusius", "kbd", "off", "--dry-run"],
    ] {
        let cli = Cli::try_parse_from(argv).unwrap();
        let (code, out) = run_with_sysfs(cli, sysfs.clone());
        assert_eq!(code, 0, "kbd cmd {:?} failed: {out}", argv);
    }

    // Daemon simulated dry-runs
    for argv in [
        &["asusius", "daemon", "status", "--json"][..],
        &["asusius", "daemon", "start", "--dry-run"],
        &["asusius", "daemon", "stop", "--dry-run"],
        &["asusius", "daemon", "restart", "--dry-run"],
    ] {
        let cli = Cli::try_parse_from(argv).unwrap();
        let (code, out) = run_with_sysfs(cli, sysfs.clone());
        assert_eq!(code, 0, "daemon cmd {:?} failed: {out}", argv);
    }
}

#[test]
fn agent_services_and_updates_subcommands_roundtrip() {
    let (dir, _g) = setup_fake_env();
    let sysfs = SysfsBackend::with_root(dir.path());

    // Agent grant / status / schema / revoke
    for argv in [
        &[
            "asusius",
            "agent",
            "grant",
            "control-basic",
            "--for",
            "1h",
            "--json",
        ][..],
        &["asusius", "agent", "status", "--json"],
        &["asusius", "agent", "pending", "--json"],
        &["asusius", "agent", "audit", "--tail", "5"],
        &["asusius", "agent", "schema"],
        &["asusius", "agent", "revoke", "--json"],
    ] {
        let cli = Cli::try_parse_from(argv).unwrap();
        let (code, out) = run_with_sysfs(cli, sysfs.clone());
        assert_eq!(code, 0, "agent cmd {:?} failed: {out}", argv);
    }

    // Services fake list + show + dry-run action
    let c_list = Cli::try_parse_from(["asusius", "services", "list", "--json"]).unwrap();
    let (code, out) = run_with_sysfs(c_list, sysfs.clone());
    assert_eq!(code, 0, "{out}");
    let svcs: Vec<Value> = serde_json::from_str(&out).unwrap();
    assert!(!svcs.is_empty());

    // Updates subcommands (list, check, refresh, changelog, history, apply --dry-run)
    for argv in [
        &["asusius", "updates", "list"][..],
        &["asusius", "updates", "check", "--json"],
        &[
            "asusius", "updates", "refresh", "--source", "firmware", "--json",
        ],
        &["asusius", "updates", "changelog", "bash"],
        &["asusius", "updates", "history", "--since", "7d"],
        &[
            "asusius",
            "updates",
            "apply",
            "--source",
            "firmware",
            "--dry-run",
            "--json",
        ],
    ] {
        let cli = Cli::try_parse_from(argv).unwrap();
        let (code, out) = run_with_sysfs(cli, sysfs.clone());
        assert_eq!(code, 0, "updates cmd {:?} failed: {out}", argv);
    }

    // Aura Moods list + dry-run alias support + services --scope
    for argv in [
        &["asusius", "kbd", "mood", "list", "--json"][..],
        &["asusius", "kbd", "mood", "bordeaux", "--dry-run", "--json"],
        &["asusius", "kbd", "mood", "tuscan-brass", "--dry-run"],
        &["asusius", "services", "list", "--scope", "user", "--json"],
    ] {
        let cli = Cli::try_parse_from(argv).unwrap();
        let (code, out) = run_with_sysfs(cli, sysfs.clone());
        assert_eq!(code, 0, "parity cmd {:?} failed: {out}", argv);
    }
}

#[test]
fn a2_cli_scenarios_scope_snapshot_and_preserve_manual_edits() {
    let (dir, _g) = setup_fake_env();
    let sysfs = SysfsBackend::with_root(dir.path());
    sysfs.set_battery_threshold(75).unwrap();

    // 1) Balanced leaves charge_limit untouched -> later edit to 90 survives restore.
    let cli = Cli::try_parse_from(["asusius", "--json", "scenarios", "apply", "balanced"]).unwrap();
    let (code, out) = run_with_sysfs(cli, sysfs.clone());
    assert_eq!(code, 0, "{out}");
    sysfs.set_battery_threshold(90).unwrap();
    let cli = Cli::try_parse_from(["asusius", "--json", "scenarios", "restore"]).unwrap();
    let (code, out) = run_with_sysfs(cli, sysfs.clone());
    assert_eq!(code, 0, "{out}");
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 90);

    // 2) Quiet Study sets charge_limit=80 -> user sets 90 -> restore preserves 90 and reports conflict.
    sysfs.set_battery_threshold(75).unwrap();
    let cli =
        Cli::try_parse_from(["asusius", "--json", "scenarios", "apply", "quiet-study"]).unwrap();
    let (code, out) = run_with_sysfs(cli, sysfs.clone());
    assert_eq!(code, 0, "{out}");
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 80);

    sysfs.set_battery_threshold(90).unwrap();
    let cli = Cli::try_parse_from(["asusius", "--json", "scenarios", "restore"]).unwrap();
    let (code, out) = run_with_sysfs(cli, sysfs.clone());
    assert_eq!(code, 0, "{out}");
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 90);
    let rep: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(rep["conflicts"][0]["field"], "charge_limit");
    assert_eq!(rep["conflicts"][0]["previous"], "75");
    assert_eq!(rep["conflicts"][0]["expected_applied"], "80");
    assert_eq!(rep["conflicts"][0]["observed_current"], "90");
}

#[test]
fn a3_cli_apply_blocked_state_dir_and_corrupt_snapshot_preserved() {
    let (dir, _g) = setup_fake_env();
    let sysfs = SysfsBackend::with_root(dir.path());
    sysfs.set_battery_threshold(75).unwrap();

    let state_file = dir.path().join("state_blocker");
    fs::write(&state_file, "blocker").unwrap();
    let prev_state = std::env::var_os("ASUSIUS_STATE_DIR");
    std::env::set_var("ASUSIUS_STATE_DIR", &state_file);

    let cli =
        Cli::try_parse_from(["asusius", "--json", "scenarios", "apply", "quiet-study"]).unwrap();
    let (code, out) = run_with_sysfs(cli, sysfs.clone());
    assert_eq!(code, 1);
    assert!(out.contains("Nothing changed"), "unexpected output: {out}");
    assert_eq!(
        sysfs.get_profile().unwrap(),
        asusius_core::Profile::Balanced
    );
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 75);

    let good_state = dir.path().join("state");
    fs::create_dir_all(&good_state).unwrap();
    fs::write(good_state.join("active-scenario.json"), "{corrupt").unwrap();
    std::env::set_var("ASUSIUS_STATE_DIR", &good_state);

    let cli = Cli::try_parse_from(["asusius", "--json", "scenarios", "restore"]).unwrap();
    let (code, out) = run_with_sysfs(cli, sysfs);
    assert_eq!(code, 1, "{out}");
    assert!(!good_state.join("active-scenario.json").exists());
    let preserved = fs::read_dir(&good_state)
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("active-scenario.corrupt.")
        });
    assert!(preserved, "corrupt snapshot should be preserved on disk");

    if let Some(prev) = prev_state {
        std::env::set_var("ASUSIUS_STATE_DIR", prev);
    } else {
        std::env::remove_var("ASUSIUS_STATE_DIR");
    }
}

#[test]
fn vertical_cli_quiet_study_manual_edit_and_conflict_safe_restore() {
    let (dir, _g) = setup_fake_env();
    let sysfs = SysfsBackend::with_root(dir.path());
    sysfs.set_battery_threshold(75).unwrap();
    sysfs.set_kbd_brightness(3).unwrap();

    let state_dir = dir.path().join("cli_vertical_state");
    let prev_state = std::env::var_os("ASUSIUS_STATE_DIR");
    std::env::set_var("ASUSIUS_STATE_DIR", &state_dir);

    let apply_cli =
        Cli::try_parse_from(["asusius", "--json", "scenarios", "apply", "quiet-study"]).unwrap();
    let (code, out) = run_with_sysfs(apply_cli, sysfs.clone());
    assert_eq!(code, 0, "apply failed: {out}");
    let apply_json: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(apply_json["scenario"], "quiet-study");

    assert_eq!(sysfs.get_profile().unwrap(), asusius_core::Profile::Quiet);
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 80);
    assert_eq!(sysfs.get_kbd_brightness().unwrap().0, 1);

    let snap_path = state_dir.join("active-scenario.json");
    assert!(snap_path.exists());
    let snap: asusius_core::ScenarioSnapshot =
        serde_json::from_str(&fs::read_to_string(&snap_path).unwrap()).unwrap();
    assert_eq!(snap.prev_charge_limit, Some(75));
    assert_eq!(snap.applied_charge_limit, Some(80));
    assert_eq!(snap.prev_kbd_brightness, Some(3));
    assert_eq!(snap.applied_kbd_brightness, Some(1));

    // User manually changes charge limit to 90% -> restore preserves 90% and reports conflict.
    sysfs.set_battery_threshold(90).unwrap();
    let restore_cli = Cli::try_parse_from(["asusius", "--json", "scenarios", "restore"]).unwrap();
    let (code, out) = run_with_sysfs(restore_cli, sysfs.clone());
    assert_eq!(code, 0, "restore failed: {out}");
    let rep: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(rep["conflicts"][0]["field"], "charge_limit");
    assert_eq!(rep["conflicts"][0]["previous"], "75");
    assert_eq!(rep["conflicts"][0]["expected_applied"], "80");
    assert_eq!(rep["conflicts"][0]["observed_current"], "90");

    assert_eq!(
        sysfs.get_profile().unwrap(),
        asusius_core::Profile::Balanced
    );
    assert_eq!(sysfs.get_kbd_brightness().unwrap().0, 3);
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 90);
    assert!(!snap_path.exists());

    if let Some(prev) = prev_state {
        std::env::set_var("ASUSIUS_STATE_DIR", prev);
    } else {
        std::env::remove_var("ASUSIUS_STATE_DIR");
    }
}

#[test]
fn a5_cli_scenario_plan_and_ipc_delegation_parity() {
    use asusius_core::ipc::IpcOp;
    let (dir, _g) = setup_fake_env();
    let sysfs = SysfsBackend::with_root(dir.path());

    // Dry-run emits unified ScenarioPlan with honest unavailable fields (fan preset, boost).
    let cli = Cli::try_parse_from([
        "asusius",
        "--json",
        "scenarios",
        "apply",
        "quiet-study",
        "--dry-run",
    ])
    .unwrap();
    let (code, out) = run_with_sysfs(cli, sysfs);
    assert_eq!(code, 0, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["plan"]["scenario_id"], "quiet-study");
    let steps = v["plan"]["steps"].as_array().unwrap();
    let fan = steps
        .iter()
        .find(|s| s["field"] == "fan_curve_preset")
        .unwrap();
    assert_eq!(fan["status"], "unavailable");
    assert!(
        v["summary"]
            .as_str()
            .unwrap()
            .contains("Fan preset unavailable."),
        "{out}"
    );

    // Delegation returns None when no daemon socket exists and delegates cleanly to a live listener.
    let missing_sock = dir.path().join("no.sock");
    assert!(asusius_cli::try_delegate_scenario_ipc(
        &missing_sock,
        IpcOp::RestoreScenario,
        serde_json::json!({})
    )
    .is_none());
    let sock_path = dir.path().join("test-ipc.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
    let srv = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        let (stream, _) = listener.accept().unwrap();
        let mut rd = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        rd.read_line(&mut line).unwrap();
        let req: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(req["op"], "apply_scenario");
        let resp = serde_json::json!({
            "v": 1,
            "id": req["id"],
            "ok": true,
            "data": { "scenario": "quiet-study", "summary": "Quiet profile set." },
            "error": null
        });
        let mut wr = stream;
        writeln!(wr, "{resp}").unwrap();
    });
    let delegated = asusius_cli::try_delegate_scenario_ipc(
        &sock_path,
        IpcOp::ApplyScenario,
        serde_json::json!({ "id": "quiet-study" }),
    )
    .unwrap()
    .unwrap();
    assert_eq!(delegated["scenario"], "quiet-study");
    srv.join().unwrap();
}
