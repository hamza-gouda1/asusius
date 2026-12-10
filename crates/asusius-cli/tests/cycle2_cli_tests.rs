// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

//! Cycle 2 exhaustive CLI & MCP subcommand tests covering `updates check`,
//! `updates apply --dry-run/--yes`, live `capabilities`, `doctor --hardware-report`,
//! input validation, and JSON-RPC error matrices.

use std::fs;
use std::path::Path;

use asusius_cli::{build_hardware_report, run_with_sysfs, Cli};
use asusius_core::sanitize::RedactContext;
use asusius_sys::sysfs::SysfsBackend;
use clap::Parser;
use proptest::prelude::*;
use serde_json::Value;
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(par) = p.parent() {
        fs::create_dir_all(par).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn fake_sysfs_dir() -> tempfile::TempDir {
    let d = tempdir().unwrap();
    let r = d.path();
    mk(r, "etc/os-release", "PRETTY_NAME=\"Ubuntu 24.04.5 LTS\"\n");
    mk(r, "sys/firmware/acpi/platform_profile", "balanced\n");
    mk(
        r,
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance\n",
    );
    mk(
        r,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "80\n",
    );
    mk(r, "sys/class/power_supply/BAT0/capacity", "80\n");
    mk(r, "sys/class/power_supply/BAT0/status", "Not charging\n");
    mk(r, "sys/class/leds/asus::kbd_backlight/brightness", "2\n");
    mk(
        r,
        "sys/class/leds/asus::kbd_backlight/max_brightness",
        "3\n",
    );
    mk(r, "sys/class/dmi/id/sys_vendor", "ASUSTeK COMPUTER INC.\n");
    mk(
        r,
        "sys/class/dmi/id/product_name",
        "ASUS TUF Gaming F16 FX608JHR\n",
    );
    mk(r, "sys/class/dmi/id/board_name", "FX608JHR\n");
    mk(r, "sys/class/dmi/id/bios_version", "309\n");
    d
}

fn run_cli(root: &Path, args: &[&str]) -> (i32, String) {
    match Cli::try_parse_from(args) {
        Ok(cli) => run_with_sysfs(cli, SysfsBackend::with_root(root.to_path_buf())),
        Err(e) => (2, e.to_string()),
    }
}

#[test]
fn cli_updates_check_text_and_json_work_under_fake_root() {
    let d = fake_sysfs_dir();
    let (rc_txt, out_txt) = run_cli(d.path(), &["asusius", "updates", "check"]);
    assert_eq!(rc_txt, 0);
    assert!(out_txt.contains("updates available"));

    let (rc_json, out_json) = run_cli(d.path(), &["asusius", "--json", "updates", "check"]);
    assert_eq!(rc_json, 0);
    let v: Value = serde_json::from_str(&out_json).expect("valid updates check json");
    assert!(v["sources"].as_array().is_some_and(|a| !a.is_empty()));
}

#[test]
fn cli_updates_apply_requires_yes_or_dry_run_and_previews_filters() {
    let d = fake_sysfs_dir();
    let (rc_refuse, out_refuse) = run_cli(d.path(), &["asusius", "updates", "apply"]);
    assert_eq!(rc_refuse, 1);
    assert!(out_refuse.contains("--yes") || out_refuse.contains("--dry-run"));

    let (rc_dry, out_dry) = run_cli(
        d.path(),
        &["asusius", "--json", "updates", "apply", "--dry-run"],
    );
    assert_eq!(rc_dry, 0);
    let v: Value = serde_json::from_str(&out_dry).unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 3);

    let (rc_sec, out_sec) = run_cli(
        d.path(),
        &[
            "asusius",
            "--json",
            "updates",
            "apply",
            "--dry-run",
            "--security-only",
        ],
    );
    assert_eq!(rc_sec, 0);
    let vs: Value = serde_json::from_str(&out_sec).unwrap();
    assert_eq!(vs["items"].as_array().unwrap().len(), 1);

    let (rc_src, out_src) = run_cli(
        d.path(),
        &[
            "asusius",
            "--json",
            "updates",
            "apply",
            "--dry-run",
            "--source",
            "snap",
        ],
    );
    assert_eq!(rc_src, 0);
    let vsrc: Value = serde_json::from_str(&out_src).unwrap();
    assert_eq!(vsrc["items"].as_array().unwrap().len(), 1);
}

macro_rules! cli_arg_matrix {
    ($($fn_name:ident => ($args:expr, $exp_rc:expr, $needle:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let d = fake_sysfs_dir();
                let (rc, out) = run_cli(d.path(), $args);
                assert_eq!(rc, $exp_rc, "unexpected rc on {:?}: {}", $args, out);
                assert!(out.contains($needle), "missing '{}' in: {}", $needle, out);
            }
        )+
    };
}

cli_arg_matrix! {
    c2_status_text => (&["asusius", "status"], 0, "profile"),
    c2_status_json => (&["asusius", "--json", "status"], 0, "\"profile\""),
    c2_caps_text => (&["asusius", "capabilities"], 0, "sysfs"),
    c2_caps_json => (&["asusius", "--json", "capabilities"], 0, "\"backend\""),
    c2_doctor_md => (&["asusius", "doctor", "--hardware-report"], 0, "Anonymized Asusius Hardware Report"),
    c2_doctor_json => (&["asusius", "doctor", "--hardware-report", "--format", "json"], 0, "\"matched_quirk\""),
    c2_prof_get => (&["asusius", "profile", "get"], 0, "balanced"),
    c2_prof_quiet_dry => (&["asusius", "profile", "set", "quiet", "--dry-run"], 0, "dry run"),
    c2_prof_bal_dry => (&["asusius", "profile", "set", "balanced", "--dry-run"], 0, "dry run"),
    c2_prof_perf_dry => (&["asusius", "profile", "set", "performance", "--dry-run"], 0, "dry run"),
    c2_prof_bad => (&["asusius", "profile", "set", "invalid-mode"], 1, "error"),
    c2_bat_60_dry => (&["asusius", "battery", "limit", "60", "--dry-run"], 0, "60%"),
    c2_bat_80_dry => (&["asusius", "battery", "limit", "80", "--dry-run"], 0, "80%"),
    c2_bat_100_dry => (&["asusius", "battery", "limit", "100", "--dry-run"], 0, "100%"),
    c2_bat_10 => (&["asusius", "battery", "limit", "10"], 1, "error"),
    c2_bat_120 => (&["asusius", "battery", "limit", "120"], 1, "error"),
    c2_telemetry_json => (&["asusius", "--json", "telemetry"], 0, "\"cpu_temp_c\""),
    c2_culprits_json => (&["asusius", "--json", "culprits"], 0, "\"dgpu_active\""),
    c2_upd_check_refresh => (&["asusius", "updates", "check", "--refresh"], 0, "updates available"),
    c2_upd_check_skip => (&["asusius", "updates", "check", "--skip-unreachable"], 0, "updates available"),
    c2_upd_apply_yes_fake => (&["asusius", "updates", "apply", "--yes"], 0, "Applied/checked"),
    c2_upd_apply_sec_yes => (&["asusius", "--json", "updates", "apply", "--yes", "--security-only"], 0, "\"trigger\""),
    c2_mcp_cfg => (&["asusius", "mcp", "--print-config"], 0, "\"mcpServers\""),
    c2_scen_list => (&["asusius", "scenarios", "list"], 0, "balanced"),
    c2_scen_show => (&["asusius", "scenarios", "show", "quiet-study"], 0, "Quiet"),
    c2_analytics_24h => (&["asusius", "--json", "analytics", "--since", "24h"], 0, "\"total_samples\""),
}

#[test]
fn hardware_report_scrubs_custom_tokens() {
    let d = fake_sysfs_dir();
    let sysfs = SysfsBackend::with_root(d.path().to_path_buf());
    mk(
        d.path(),
        "sys/class/dmi/id/product_name",
        "ASUS TUF owned by secretuser at /home/secretuser host.example\n",
    );
    let ctx = RedactContext {
        home: Some("/home/secretuser".into()),
        user: Some("secretuser".into()),
        hostname: Some("host.example".into()),
        serial_tokens: vec![],
    };
    let rep = build_hardware_report(&sysfs, &ctx);
    let txt = rep.to_string();
    assert!(!txt.contains("secretuser"));
    assert!(!txt.contains("host.example"));
}

proptest! {
    #[test]
    fn prop_battery_limit_rejects_outside_range(pct in -100i64..200) {
        let d = fake_sysfs_dir();
        let s = pct.to_string();
        let (rc, _) = run_cli(d.path(), &["asusius", "battery", "limit", "--dry-run", "--", &s]);
        if (20..=100).contains(&pct) {
            prop_assert_eq!(rc, 0);
        } else {
            prop_assert_ne!(rc, 0);
        }
    }
}

macro_rules! cli_edge_matrix {
    ($($fn_name:ident => ($args:expr, $exp_rc:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let d = fake_sysfs_dir();
                let (rc, _) = run_cli(d.path(), $args);
                assert_eq!(rc, $exp_rc, "args={:?}", $args);
            }
        )+
    };
}

cli_edge_matrix! {
    ed_bat_0 => (&["asusius", "battery", "limit", "0"], 1),
    ed_bat_19 => (&["asusius", "battery", "limit", "19"], 1),
    ed_bat_20 => (&["asusius", "battery", "limit", "20", "--dry-run"], 0),
    ed_bat_50 => (&["asusius", "battery", "limit", "50", "--dry-run"], 0),
    ed_bat_101 => (&["asusius", "battery", "limit", "101"], 1),
    ed_bat_neg5 => (&["asusius", "battery", "limit", "--", "-5"], 1),
    ed_prof_empty => (&["asusius", "profile", "set", ""], 1),
    ed_prof_q => (&["asusius", "profile", "set", "quiet", "--dry-run"], 0),
    ed_prof_b => (&["asusius", "profile", "set", "balanced", "--dry-run"], 0),
    ed_prof_p => (&["asusius", "profile", "set", "performance", "--dry-run"], 0),
    ed_scen_unknown => (&["asusius", "scenarios", "show", "nonexistent"], 1),
    ed_scen_apply_dry => (&["asusius", "scenarios", "apply", "quiet-study", "--dry-run"], 0),
    ed_upd_apply_dry_all => (&["asusius", "updates", "apply", "--dry-run"], 0),
    ed_upd_apply_dry_apt => (&["asusius", "updates", "apply", "--dry-run", "--source", "apt"], 0),
    ed_upd_apply_dry_fwupd => (&["asusius", "updates", "apply", "--dry-run", "--source", "fwupd"], 0),
    ed_upd_apply_dry_flatpak => (&["asusius", "updates", "apply", "--dry-run", "--source", "flatpak"], 0),
    ed_upd_preflight => (&["asusius", "updates", "preflight", "--timeout", "1"], 0),
    ed_limits_json => (&["asusius", "--json", "limits"], 0),
    ed_doctor_text => (&["asusius", "doctor"], 0),
    ed_status_json => (&["asusius", "--json", "status"], 0),
}
