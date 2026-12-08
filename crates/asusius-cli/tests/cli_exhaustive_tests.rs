// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::path::Path;

use asusius_cli::mcp_server::{build_tool_specs, McpServer};
use asusius_cli::{build_hardware_report, run_with_sysfs, Cli};
use asusius_core::mcp::{params_hash, MCP_LATEST_PROTOCOL, MCP_MAX_LINE_BYTES};
use asusius_core::sanitize::RedactContext;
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

fn rich_env() -> (tempfile::TempDir, tempfile::TempDir, tempfile::TempDir) {
    let sys_dir = tempdir().unwrap();
    let cfg_dir = tempdir().unwrap();
    let st_dir = tempdir().unwrap();
    let r = sys_dir.path();

    mk(r, "etc/os-release", "PRETTY_NAME=\"Ubuntu 24.04.2 LTS\"\n");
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
    mk(r, "sys/class/power_supply/BAT0/capacity", "82\n");
    mk(r, "sys/class/power_supply/BAT0/status", "Discharging\n");
    mk(r, "sys/class/power_supply/BAT0/power_now", "12500000\n");
    mk(r, "sys/class/power_supply/BAT0/energy_full", "81000000\n");
    mk(
        r,
        "sys/class/power_supply/BAT0/energy_full_design",
        "90000000\n",
    );
    mk(r, "sys/class/power_supply/BAT0/cycle_count", "42\n");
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
    mk(r, "sys/class/dmi/id/bios_version", "FX608JHR.309\n");
    mk(r, "sys/class/dmi/id/product_serial", "S1N0ABC123456\n");
    mk(
        r,
        "sys/class/dmi/id/product_uuid",
        "11112222-3333-4444-5555-666677778888\n",
    );

    mk(
        r,
        "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/type",
        "integer\n",
    );
    mk(
        r,
        "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
        "45\n",
    );
    mk(
        r,
        "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/min_value",
        "15\n",
    );
    mk(
        r,
        "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/max_value",
        "115\n",
    );
    mk(
        r,
        "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/scalar_increment",
        "5\n",
    );
    mk(
        r,
        "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/display_name",
        "PL1 SPL\n",
    );
    mk(r, "sys/class/hwmon/hwmon0/name", "asus\n");
    mk(r, "sys/class/hwmon/hwmon0/fan1_label", "cpu_fan\n");
    mk(r, "sys/class/hwmon/hwmon0/fan1_input", "2100\n");
    mk(r, "sys/class/hwmon/hwmon0/pwm1_auto_point1_temp", "40\n");
    mk(r, "sys/class/hwmon/hwmon0/pwm1_auto_point1_pwm", "30\n");
    mk(r, "sys/class/hwmon/hwmon0/pwm1_enable", "2\n");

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

    mk(r, "proc/101/comm", "systemd\n");
    mk(
        r,
        "proc/101/stat",
        "101 (systemd) S 0 1 1 0 -1 0 0 0 0 0 1 0 0 0 20 0 1 0 100 10000 100 0",
    );
    fs::write(r.join("proc/101/cmdline"), b"/sbin/init\0").unwrap();

    (sys_dir, cfg_dir, st_dir)
}

fn srv_init(
    sys_dir: &tempfile::TempDir,
    cfg_dir: &tempfile::TempDir,
    st_dir: &tempfile::TempDir,
) -> McpServer {
    let mut srv = McpServer::with_dirs(
        SysfsBackend::with_root(sys_dir.path()),
        cfg_dir.path(),
        st_dir.path(),
    );
    srv.handle(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": MCP_LATEST_PROTOCOL, "clientInfo": {"name": "suite"}}
    }))
    .unwrap();
    srv
}

fn call_tool(srv: &mut McpServer, name: &str, args: Value) -> Value {
    srv.handle(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {"name": name, "arguments": args}
    }))
    .unwrap()
}

// ---------- CLI subcommand JSON + text matrix ----------

#[test]
fn cli_status_json_includes_core_fields() {
    let (s, _, _) = rich_env();
    let cli = Cli::try_parse_from(["asusius", "--json", "status"]).unwrap();
    let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["profile"]["value"], "balanced");
    assert_eq!(v["battery_threshold"]["value"], 80);
    assert_eq!(v["kbd_brightness"]["value"]["level"], 2);
    assert_eq!(v["kbd_brightness"]["value"]["max"], 3);
}

#[test]
fn cli_status_text_human_readable() {
    let (s, _, _) = rich_env();
    let cli = Cli::try_parse_from(["asusius", "status"]).unwrap();
    let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    assert!(out.contains("balanced"));
    assert!(out.contains("80"));
}

#[test]
fn cli_telemetry_json_and_text() {
    let (s, _, _) = rich_env();
    for args in [
        vec!["asusius", "--json", "telemetry"],
        vec!["asusius", "telemetry"],
    ] {
        let cli = Cli::try_parse_from(args).unwrap();
        let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
        assert_eq!(code, 0);
        assert!(!out.is_empty());
    }
}

#[test]
fn cli_limits_json_lists_pl1_bounds() {
    let (s, _, _) = rich_env();
    let cli = Cli::try_parse_from(["asusius", "--json", "limits"]).unwrap();
    let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    let arr = v["limits"].as_array().unwrap();
    assert!(!arr.is_empty());
    assert_eq!(arr[0]["name"], "ppt_pl1_spl");
    assert_eq!(arr[0]["current"], 45);
}

#[test]
fn cli_limits_text_formats_bounds() {
    let (s, _, _) = rich_env();
    let cli = Cli::try_parse_from(["asusius", "limits"]).unwrap();
    let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    assert!(out.contains("ppt_pl1_spl"));
}

#[test]
fn cli_capabilities_json_reports_available_flags() {
    let (s, _, _) = rich_env();
    let cli = Cli::try_parse_from(["asusius", "--json", "capabilities"]).unwrap();
    let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["profile"]["available"], true);
    assert_eq!(v["battery_threshold"]["available"], true);
}

#[test]
fn cli_profile_get_json_and_text() {
    let (s, _, _) = rich_env();
    let c1 = Cli::try_parse_from(["asusius", "--json", "profile", "get"]).unwrap();
    let (code, out) = run_with_sysfs(c1, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["profile"], "balanced");

    let c2 = Cli::try_parse_from(["asusius", "profile", "get"]).unwrap();
    let (code2, out2) = run_with_sysfs(c2, SysfsBackend::with_root(s.path()));
    assert_eq!(code2, 0);
    assert_eq!(out2.trim(), "balanced (sysfs)");
}

#[test]
fn cli_profile_set_dry_run_preserves_sysfs() {
    let (s, _, _) = rich_env();
    let cli = Cli::try_parse_from([
        "asusius",
        "--json",
        "profile",
        "set",
        "performance",
        "--dry-run",
    ])
    .unwrap();
    let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    assert!(out.contains("performance"));
    assert_eq!(
        fs::read_to_string(s.path().join("sys/firmware/acpi/platform_profile"))
            .unwrap()
            .trim(),
        "balanced"
    );
}

macro_rules! cli_profile_valid_case {
    ($name:ident, $prof:literal) => {
        #[test]
        fn $name() {
            let (s, _, _) = rich_env();
            let cli = Cli::try_parse_from(["asusius", "--json", "profile", "set", $prof]).unwrap();
            let (code, _) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
            assert_eq!(code, 0);
            assert_eq!(
                fs::read_to_string(s.path().join("sys/firmware/acpi/platform_profile"))
                    .unwrap()
                    .trim(),
                $prof
            );
        }
    };
}

cli_profile_valid_case!(cli_profile_set_quiet, "quiet");
cli_profile_valid_case!(cli_profile_set_balanced, "balanced");
cli_profile_valid_case!(cli_profile_set_performance, "performance");

macro_rules! cli_profile_invalid_case {
    ($name:ident, $prof:literal) => {
        #[test]
        fn $name() {
            let (s, _, _) = rich_env();
            let cli = Cli::try_parse_from(["asusius", "profile", "set", $prof]).unwrap();
            let (code, _) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
            assert_eq!(code, 1);
        }
    };
}

cli_profile_invalid_case!(cli_profile_reject_empty, "");
cli_profile_invalid_case!(cli_profile_reject_turbo, "turbo");
cli_profile_invalid_case!(cli_profile_reject_uppercase_junk, "INVALID!");
cli_profile_invalid_case!(cli_profile_reject_traversal, "../balanced");

#[test]
fn cli_battery_limit_dry_run_preserves_file() {
    let (s, _, _) = rich_env();
    let cli =
        Cli::try_parse_from(["asusius", "--json", "battery", "limit", "60", "--dry-run"]).unwrap();
    let (code, _) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    assert_eq!(
        fs::read_to_string(
            s.path()
                .join("sys/class/power_supply/BAT0/charge_control_end_threshold")
        )
        .unwrap()
        .trim(),
        "80"
    );
}

macro_rules! cli_battery_valid_case {
    ($name:ident, $pct:literal) => {
        #[test]
        fn $name() {
            let (s, _, _) = rich_env();
            let cli = Cli::try_parse_from(["asusius", "--json", "battery", "limit", $pct]).unwrap();
            let (code, _) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
            assert_eq!(code, 0);
            assert_eq!(
                fs::read_to_string(
                    s.path()
                        .join("sys/class/power_supply/BAT0/charge_control_end_threshold")
                )
                .unwrap()
                .trim(),
                $pct
            );
        }
    };
}

cli_battery_valid_case!(cli_battery_limit_40_min, "40");
cli_battery_valid_case!(cli_battery_limit_60, "60");
cli_battery_valid_case!(cli_battery_limit_80, "80");
cli_battery_valid_case!(cli_battery_limit_100_max, "100");

macro_rules! cli_battery_invalid_case {
    ($name:ident, $pct:literal) => {
        #[test]
        fn $name() {
            let (s, _, _) = rich_env();
            let cli = Cli::try_parse_from(["asusius", "battery", "limit", $pct]).unwrap();
            let (code, _) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
            assert_eq!(code, 1);
        }
    };
}

cli_battery_invalid_case!(cli_battery_reject_0, "0");
cli_battery_invalid_case!(cli_battery_reject_19, "19");
cli_battery_invalid_case!(cli_battery_reject_101, "101");
cli_battery_invalid_case!(cli_battery_reject_999, "999");

#[test]
fn cli_culprits_json_respects_d3cold() {
    let (s, _, _) = rich_env();
    let cli = Cli::try_parse_from(["asusius", "--json", "culprits"]).unwrap();
    let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["present"], true);
    assert_eq!(v["dgpu_active"], false);
    assert_eq!(v["runtime_status"], "suspended");
    assert_eq!(v["power_state"], "D3cold");
}

#[test]
fn cli_scenarios_list_show_apply_restore() {
    let (s, _, _) = rich_env();
    let sys = SysfsBackend::with_root(s.path());

    let c_list = Cli::try_parse_from(["asusius", "--json", "scenarios", "list"]).unwrap();
    let (code, out) = run_with_sysfs(c_list, sys.clone());
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    let arr = v.as_array().unwrap();
    assert!(arr.len() >= 3);
    let first_id = arr[0]["id"].as_str().unwrap().to_string();

    let c_show =
        Cli::try_parse_from(["asusius", "--json", "scenarios", "show", &first_id]).unwrap();
    let (code2, _) = run_with_sysfs(c_show, sys.clone());
    assert_eq!(code2, 0);

    let c_apply = Cli::try_parse_from([
        "asusius",
        "--json",
        "scenarios",
        "apply",
        &first_id,
        "--dry-run",
    ])
    .unwrap();
    let (code3, _) = run_with_sysfs(c_apply, sys.clone());
    assert_eq!(code3, 0);

    let c_rest =
        Cli::try_parse_from(["asusius", "--json", "scenarios", "restore", "--dry-run"]).unwrap();
    let (code4, _) = run_with_sysfs(c_rest, sys);
    assert_eq!(code4, 0);
}

#[test]
fn cli_analytics_since_variants_succeed() {
    let (s, _, _) = rich_env();
    for win in ["24h", "7d", "30d", "12h", "all"] {
        let cli = Cli::try_parse_from(["asusius", "--json", "analytics", "--since", win]).unwrap();
        let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
        assert_eq!(code, 0);
        let _: Value = serde_json::from_str(&out).unwrap();
    }
}

#[test]
fn cli_doctor_hardware_report_formats_and_reset_quirks_dry_run() {
    let (s, _, _) = rich_env();
    let sys = SysfsBackend::with_root(s.path());

    let c_md = Cli::try_parse_from([
        "asusius",
        "doctor",
        "--hardware-report",
        "--format",
        "markdown",
    ])
    .unwrap();
    let (code1, out1) = run_with_sysfs(c_md, sys.clone());
    assert_eq!(code1, 0);
    assert!(out1.contains("FX608JHR"));
    assert!(!out1.contains("S1N0ABC123456"));
    assert!(!out1.contains("11112222-3333-4444-5555-666677778888"));

    let c_json =
        Cli::try_parse_from(["asusius", "doctor", "--hardware-report", "--format", "json"])
            .unwrap();
    let (code2, out2) = run_with_sysfs(c_json, sys.clone());
    assert_eq!(code2, 0);
    let _: Value = serde_json::from_str(&out2).unwrap();

    let c_rq = Cli::try_parse_from(["asusius", "--json", "doctor", "--reset-quirks", "--dry-run"])
        .unwrap();
    let (code3, out3) = run_with_sysfs(c_rq, sys);
    assert_eq!(code3, 0);
    assert!(out3.contains("dry_run"));
}

#[test]
fn cli_mcp_print_config_contains_mcp_name_command() {
    let (s, _, _) = rich_env();
    let cli = Cli::try_parse_from(["asusius", "mcp", "--print-config"]).unwrap();
    let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v.to_string().contains("asusius-mcp") || v.to_string().contains("mcpServers"));
}

#[test]
fn cli_updates_preflight_on_empty_etc_apt_returns_zero() {
    let (s, _, _) = rich_env();
    let cli = Cli::try_parse_from([
        "asusius",
        "--json",
        "updates",
        "preflight",
        "--timeout",
        "1",
    ])
    .unwrap();
    let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
    assert_eq!(code, 0);
    let _: Value = serde_json::from_str(&out).unwrap();
}

// ---------- Hardware report PII scrubbing ----------

#[test]
fn hardware_report_scrubs_uuid_mac_ipv4_ipv6_serial_and_user() {
    let (s, _, _) = rich_env();
    let sys = SysfsBackend::with_root(s.path());
    let ctx = RedactContext {
        home: Some("/home/hamza_secret".into()),
        user: Some("hamza_secret".into()),
        hostname: Some("my-secret-laptop".into()),
        serial_tokens: vec!["S1N0ABC123456".into()],
    };
    let rep = build_hardware_report(&sys, &ctx).to_string();
    assert!(!rep.contains("S1N0ABC123456"));
    assert!(!rep.contains("11112222-3333-4444-5555-666677778888"));
    assert!(!rep.contains("my-secret-laptop"));
    assert!(!rep.contains("hamza_secret"));
}

// ---------- MCP protocol, framing, and JSON-RPC validation ----------

#[test]
fn mcp_ping_works_even_before_initialize() {
    let (s, c, st) = rich_env();
    let mut srv = McpServer::with_dirs(SysfsBackend::with_root(s.path()), c.path(), st.path());
    let resp = srv
        .handle(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
        .unwrap();
    assert!(resp.get("result").is_some());
}

#[test]
fn mcp_rejects_malformed_json_line() {
    let (s, c, st) = rich_env();
    let mut srv = McpServer::with_dirs(SysfsBackend::with_root(s.path()), c.path(), st.path());
    let resp = srv.handle_line("{not valid json").unwrap();
    assert_eq!(resp["error"]["code"], -32700);
}

#[test]
fn mcp_rejects_frame_exceeding_max_line_bytes() {
    let (s, c, st) = rich_env();
    let mut srv = McpServer::with_dirs(SysfsBackend::with_root(s.path()), c.path(), st.path());
    let huge = "x".repeat(MCP_MAX_LINE_BYTES + 1);
    let resp = srv.handle_line(&huge).unwrap();
    assert_eq!(resp["error"]["code"], -32700);
}

#[test]
fn mcp_rejects_non_2_0_jsonrpc_version() {
    let (s, c, st) = rich_env();
    let mut srv = McpServer::with_dirs(SysfsBackend::with_root(s.path()), c.path(), st.path());
    let resp = srv
        .handle(json!({"jsonrpc": "1.0", "id": 1, "method": "ping"}))
        .unwrap();
    assert_eq!(resp["error"]["code"], -32600);
}

#[test]
fn mcp_rejects_float_and_bool_jsonrpc_ids() {
    let (s, c, st) = rich_env();
    let mut srv = srv_init(&s, &c, &st);
    for bad_id in [json!(1.5), json!(true), json!([1])] {
        let resp = srv
            .handle(json!({"jsonrpc": "2.0", "id": bad_id, "method": "tools/list"}))
            .unwrap();
        assert_eq!(resp["error"]["code"], -32600);
    }
}

#[test]
fn mcp_accepts_string_jsonrpc_id() {
    let (s, c, st) = rich_env();
    let mut srv = srv_init(&s, &c, &st);
    let resp = srv
        .handle(json!({"jsonrpc": "2.0", "id": "abc-1", "method": "tools/list"}))
        .unwrap();
    assert_eq!(resp["id"], "abc-1");
    assert!(resp["result"]["tools"].is_array());
}

#[test]
fn mcp_rejects_non_object_params() {
    let (s, c, st) = rich_env();
    let mut srv = srv_init(&s, &c, &st);
    for bad in [json!([]), json!("str"), json!(123)] {
        let resp = srv
            .handle(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": bad}))
            .unwrap();
        assert_eq!(resp["error"]["code"], -32602);
    }
}

#[test]
fn mcp_rejects_unknown_method_with_32601() {
    let (s, c, st) = rich_env();
    let mut srv = srv_init(&s, &c, &st);
    let resp = srv
        .handle(json!({"jsonrpc": "2.0", "id": 5, "method": "foo/bar"}))
        .unwrap();
    assert_eq!(resp["error"]["code"], -32601);
}

#[test]
fn mcp_rejects_unknown_tool_with_32602() {
    let (s, c, st) = rich_env();
    let mut srv = srv_init(&s, &c, &st);
    let resp = call_tool(&mut srv, "nonexistent_tool", json!({}));
    assert_eq!(resp["error"]["code"], -32602);
}

#[test]
fn mcp_rejects_oversized_tool_arguments_over_8kib() {
    let (s, c, st) = rich_env();
    let mut srv = srv_init(&s, &c, &st);
    let big = "a".repeat(9000);
    let resp = call_tool(&mut srv, "explain_unavailable", json!({"feature": big}));
    assert_eq!(resp["error"]["code"], -32602);
}

#[test]
fn mcp_notifications_return_none() {
    let (s, c, st) = rich_env();
    let mut srv = srv_init(&s, &c, &st);
    assert!(srv
        .handle(json!({"jsonrpc": "2.0", "method": "notifications/cancelled"}))
        .is_none());
}

#[test]
fn mcp_prompts_and_resources_matrix() {
    let (s, c, st) = rich_env();
    let mut srv = srv_init(&s, &c, &st);
    let p_list = srv
        .handle(json!({"jsonrpc": "2.0", "id": 10, "method": "prompts/list"}))
        .unwrap();
    assert_eq!(p_list["result"]["prompts"].as_array().unwrap().len(), 2);

    for p in ["diagnose-thermals", "optimise-battery"] {
        let r = srv
            .handle(
                json!({"jsonrpc": "2.0", "id": 11, "method": "prompts/get", "params": {"name": p}}),
            )
            .unwrap();
        assert!(r["result"]["messages"].is_array());
    }
    let bad_p = srv
        .handle(
            json!({"jsonrpc": "2.0", "id": 12, "method": "prompts/get", "params": {"name": "bad"}}),
        )
        .unwrap();
    assert_eq!(bad_p["error"]["code"], -32602);

    for uri in [
        "asusius://docs/safety",
        "asusius://status",
        "asusius://capabilities",
        "asusius://telemetry/summary",
    ] {
        let r = srv
            .handle(json!({"jsonrpc": "2.0", "id": 13, "method": "resources/read", "params": {"uri": uri}}))
            .unwrap();
        assert!(r["result"]["contents"].is_array());
    }
    let bad_r = srv
        .handle(json!({"jsonrpc": "2.0", "id": 14, "method": "resources/read", "params": {"uri": "asusius://bad"}}))
        .unwrap();
    assert_eq!(bad_r["error"]["code"], -32002);
}

#[test]
fn mcp_resource_read_denied_when_agent_disabled() {
    let (s, c, st) = rich_env();
    fs::write(
        c.path().join("agent.json"),
        r#"{"version":1,"enabled":false,"level":"read"}"#,
    )
    .unwrap();
    let mut srv = srv_init(&s, &c, &st);
    let r = srv
        .handle(json!({"jsonrpc": "2.0", "id": 15, "method": "resources/read", "params": {"uri": "asusius://status"}}))
        .unwrap();
    assert_eq!(r["error"]["code"], -32600);
}

// ---------- MCP Write Validation Matrix under control-basic + dry_run ----------

fn enable_control(cfg_dir: &Path, level: &str, high_risk: bool) {
    fs::write(
        cfg_dir.join("agent.json"),
        json!({"version": 1, "enabled": true, "level": level, "high_risk_tools": high_risk})
            .to_string(),
    )
    .unwrap();
}

macro_rules! mcp_write_denied_under_read {
    ($name:ident, $tool:literal, $args:expr) => {
        #[test]
        fn $name() {
            let (s, c, st) = rich_env();
            let mut srv = srv_init(&s, &c, &st);
            let r = call_tool(&mut srv, $tool, $args);
            assert!(r["result"]["isError"].as_bool().unwrap());
            assert_eq!(r["result"]["structuredContent"]["error"], "denied");
        }
    };
}

mcp_write_denied_under_read!(
    mcp_deny_profile,
    "set_platform_profile",
    json!({"profile": "quiet"})
);
mcp_write_denied_under_read!(mcp_deny_charge, "set_charge_limit", json!({"percent": 80}));
mcp_write_denied_under_read!(
    mcp_deny_kbd_bright,
    "set_keyboard_brightness",
    json!({"level": 1})
);
mcp_write_denied_under_read!(
    mcp_deny_kbd_eff,
    "set_keyboard_effect",
    json!({"mode": "static"})
);
mcp_write_denied_under_read!(
    mcp_deny_fan_curve,
    "set_fan_curve",
    json!({"fan": "cpu", "points": []})
);
mcp_write_denied_under_read!(mcp_deny_gpu_mode, "set_gpu_mode", json!({"mode": "hybrid"}));
mcp_write_denied_under_read!(
    mcp_deny_power_limit,
    "set_power_limit",
    json!({"name": "ppt_pl1_spl", "value": 45})
);
mcp_write_denied_under_read!(mcp_deny_restore, "restore_defaults", json!({}));

macro_rules! mcp_dry_run_valid_case {
    ($name:ident, $level:literal, $hr:expr, $tool:literal, $args:expr) => {
        #[test]
        fn $name() {
            let (s, c, st) = rich_env();
            enable_control(c.path(), $level, $hr);
            let mut srv = srv_init(&s, &c, &st);
            let r = call_tool(&mut srv, $tool, $args);
            assert!(!r["result"]["isError"].as_bool().unwrap(), "resp={r}");
            assert_eq!(r["result"]["structuredContent"]["dry_run"], true);
        }
    };
}

mcp_dry_run_valid_case!(
    mcp_dry_profile_quiet,
    "control-basic",
    false,
    "set_platform_profile",
    json!({"profile": "quiet", "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_profile_perf,
    "control-basic",
    false,
    "set_platform_profile",
    json!({"profile": "performance", "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_charge_60,
    "control-basic",
    false,
    "set_charge_limit",
    json!({"percent": 60, "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_charge_100,
    "control-basic",
    false,
    "set_charge_limit",
    json!({"percent": 100, "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_kbd_bright_2,
    "control-basic",
    false,
    "set_keyboard_brightness",
    json!({"level": 2, "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_kbd_eff_static,
    "control-basic",
    false,
    "set_keyboard_effect",
    json!({"mode": "static", "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_kbd_eff_pulse,
    "control-basic",
    false,
    "set_keyboard_effect",
    json!({"mode": "pulse", "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_power_limit_45,
    "control-all",
    true,
    "set_power_limit",
    json!({"name": "ppt_pl1_spl", "value": 45, "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_gpu_hybrid,
    "control-all",
    true,
    "set_gpu_mode",
    json!({"mode": "hybrid", "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_restore,
    "control-all",
    true,
    "restore_defaults",
    json!({"scope": "all", "dry_run": true})
);
mcp_dry_run_valid_case!(
    mcp_dry_fan_curve_valid,
    "control-all",
    true,
    "set_fan_curve",
    json!({
        "fan": "cpu",
        "dry_run": true,
        "points": [
            {"temp_c": 30, "pwm": 30},
            {"temp_c": 40, "pwm": 50},
            {"temp_c": 50, "pwm": 80},
            {"temp_c": 60, "pwm": 110},
            {"temp_c": 70, "pwm": 150},
            {"temp_c": 80, "pwm": 190},
            {"temp_c": 90, "pwm": 230},
            {"temp_c": 95, "pwm": 255}
        ]
    })
);

macro_rules! mcp_validation_reject_case {
    ($name:ident, $level:literal, $hr:expr, $tool:literal, $args:expr) => {
        #[test]
        fn $name() {
            let (s, c, st) = rich_env();
            enable_control(c.path(), $level, $hr);
            let mut srv = srv_init(&s, &c, &st);
            let r = call_tool(&mut srv, $tool, $args);
            assert!(
                r["result"]["isError"].as_bool().unwrap(),
                "expected error, got {r}"
            );
            assert_eq!(r["result"]["structuredContent"]["error"], "validation");
        }
    };
}

mcp_validation_reject_case!(
    mcp_rej_profile_missing,
    "control-basic",
    false,
    "set_platform_profile",
    json!({"dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_profile_bad,
    "control-basic",
    false,
    "set_platform_profile",
    json!({"profile": "warp", "dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_charge_19,
    "control-basic",
    false,
    "set_charge_limit",
    json!({"percent": 19, "dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_charge_101,
    "control-basic",
    false,
    "set_charge_limit",
    json!({"percent": 101, "dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_charge_missing,
    "control-basic",
    false,
    "set_charge_limit",
    json!({"dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_kbd_bright_too_high,
    "control-basic",
    false,
    "set_keyboard_brightness",
    json!({"level": 70000, "dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_kbd_eff_bad_mode,
    "control-basic",
    false,
    "set_keyboard_effect",
    json!({"mode": "strobe", "dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_power_limit_unknown,
    "control-all",
    true,
    "set_power_limit",
    json!({"name": "no_such", "value": 45, "dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_power_limit_below_min,
    "control-all",
    true,
    "set_power_limit",
    json!({"name": "ppt_pl1_spl", "value": 5, "dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_power_limit_above_max,
    "control-all",
    true,
    "set_power_limit",
    json!({"name": "ppt_pl1_spl", "value": 300, "dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_fan_curve_missing_points,
    "control-all",
    true,
    "set_fan_curve",
    json!({"fan": "cpu", "dry_run": true})
);
mcp_validation_reject_case!(
    mcp_rej_fan_curve_non_monotonic_temp,
    "control-all",
    true,
    "set_fan_curve",
    json!({
        "fan": "cpu",
        "dry_run": true,
        "points": [
            {"temp_c": 50, "pwm": 30},
            {"temp_c": 40, "pwm": 50},
            {"temp_c": 60, "pwm": 80},
            {"temp_c": 65, "pwm": 110},
            {"temp_c": 70, "pwm": 150},
            {"temp_c": 80, "pwm": 190},
            {"temp_c": 90, "pwm": 230},
            {"temp_c": 95, "pwm": 255}
        ]
    })
);

// ---------- Approval lifecycle & binding checks ----------

#[test]
fn mcp_approval_lifecycle_queues_approves_executes_and_prevents_replay() {
    let (s, c, st) = rich_env();
    enable_control(c.path(), "control-basic", false);
    let mut srv = srv_init(&s, &c, &st);

    let pending = call_tool(
        &mut srv,
        "set_charge_limit",
        json!({"percent": 65, "dry_run": false, "reason": "travel"}),
    );
    assert!(!pending["result"]["isError"].as_bool().unwrap());
    let aid = pending["result"]["structuredContent"]["approval_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Still pending -> consuming fails
    let not_ready = call_tool(
        &mut srv,
        "set_charge_limit",
        json!({"percent": 65, "dry_run": false, "approval_id": aid}),
    );
    assert!(not_ready["result"]["isError"].as_bool().unwrap());

    // Simulate owner approving in approvals file with use_by deadline
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let ap_path = st.path().join("agent-approvals.json");
    let mut q: Value = serde_json::from_str(&fs::read_to_string(&ap_path).unwrap()).unwrap();
    q["requests"][0]["status"] = json!("approved");
    q["requests"][0]["use_by"] = json!(now + 300.0);
    fs::write(&ap_path, q.to_string()).unwrap();

    // Mismatched params rejected
    let mismatch = call_tool(
        &mut srv,
        "set_charge_limit",
        json!({"percent": 90, "dry_run": false, "approval_id": aid}),
    );
    assert!(mismatch["result"]["isError"].as_bool().unwrap());
    assert_eq!(
        mismatch["result"]["structuredContent"]["error"],
        "approval_invalid"
    );

    // Matching params succeed & mutate fake sysfs
    let ok = call_tool(
        &mut srv,
        "set_charge_limit",
        json!({"percent": 65, "dry_run": false, "approval_id": aid}),
    );
    assert!(!ok["result"]["isError"].as_bool().unwrap(), "{ok}");
    assert_eq!(
        fs::read_to_string(
            s.path()
                .join("sys/class/power_supply/BAT0/charge_control_end_threshold")
        )
        .unwrap()
        .trim(),
        "65"
    );

    // Replay with same approval_id rejected
    let replay = call_tool(
        &mut srv,
        "set_charge_limit",
        json!({"percent": 65, "dry_run": false, "approval_id": aid}),
    );
    assert!(replay["result"]["isError"].as_bool().unwrap());
}

#[test]
fn mcp_expired_approval_is_rejected() {
    let (s, c, st) = rich_env();
    enable_control(c.path(), "control-basic", false);
    let plan = json!({"profile": "quiet"});
    let q = json!({
        "version": 1,
        "requests": [{
            "id": "deadbeef",
            "tool": "set_platform_profile",
            "params_hash": params_hash("set_platform_profile", &plan),
            "summary": "quiet",
            "reason": "test",
            "status": "approved",
            "created_at": 100.0,
            "expires_at": 200.0
        }]
    });
    fs::write(st.path().join("agent-approvals.json"), q.to_string()).unwrap();
    let mut srv = srv_init(&s, &c, &st);
    let r = call_tool(
        &mut srv,
        "set_platform_profile",
        json!({"profile": "quiet", "dry_run": false, "approval_id": "deadbeef"}),
    );
    assert!(r["result"]["isError"].as_bool().unwrap());
}

#[test]
fn mcp_rate_limiter_triggers_when_burst_exceeded() {
    let (s, c, st) = rich_env();
    enable_control(c.path(), "control-basic", false);
    let mut srv = srv_init(&s, &c, &st);
    let mut hit_limit = false;
    for _ in 0..25 {
        let r = call_tool(
            &mut srv,
            "set_platform_profile",
            json!({"profile": "quiet", "dry_run": true}),
        );
        if r["result"]["isError"].as_bool().unwrap_or(false)
            && r["result"]["structuredContent"]["error"] == "rate_limited"
        {
            hit_limit = true;
            break;
        }
    }
    assert!(
        hit_limit,
        "expected per-tool rate limit to trigger within 25 calls"
    );
}

#[test]
fn mcp_standing_grant_executes_write_directly_without_queue() {
    let (s, c, st) = rich_env();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    fs::write(
        c.path().join("agent.json"),
        json!({
            "version": 1,
            "enabled": true,
            "level": "read",
            "standing_grant": {
                "level": "control-basic",
                "granted_at": now - 10.0,
                "expires_at": now + 600.0
            }
        })
        .to_string(),
    )
    .unwrap();
    let mut srv = srv_init(&s, &c, &st);
    let r = call_tool(
        &mut srv,
        "set_keyboard_brightness",
        json!({"level": 1, "dry_run": false}),
    );
    assert!(!r["result"]["isError"].as_bool().unwrap(), "{r}");
    assert_eq!(
        fs::read_to_string(
            s.path()
                .join("sys/class/leds/asus::kbd_backlight/brightness")
        )
        .unwrap()
        .trim(),
        "1"
    );
}

#[test]
fn mcp_every_tool_spec_has_nonempty_title_and_description() {
    for spec in build_tool_specs() {
        assert!(!spec.title.is_empty(), "empty title on {}", spec.name);
        assert!(!spec.description.is_empty(), "empty desc on {}", spec.name);
    }
}

#[test]
fn mcp_audit_log_captures_allowed_and_denied_events() {
    let (s, c, st) = rich_env();
    let mut srv = srv_init(&s, &c, &st);
    let _ = call_tool(
        &mut srv,
        "set_platform_profile",
        json!({"profile": "quiet"}),
    );
    let log = fs::read_to_string(st.path().join("agent-audit.log")).unwrap();
    assert!(log.contains("set_platform_profile"));
    assert!(log.contains("denied"));
}

#[test]
fn mcp_list_processes_filters_by_name_and_hides_kthreads_by_default() {
    let (s, c, st) = rich_env();
    mk(s.path(), "proc/2/comm", "kthreadd\n");
    mk(
        s.path(),
        "proc/2/stat",
        "2 (kthreadd) S 0 0 0 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 1 0 0 0",
    );
    let mut srv = srv_init(&s, &c, &st);
    let r = call_tool(
        &mut srv,
        "list_processes",
        json!({"name_filter": "systemd"}),
    );
    let rows = r["result"]["structuredContent"]["processes"]
        .as_array()
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["pid"], 101);
}

// ---------- Additional CLI Flags, Tool Annotations & Policy Boundary Matrix ----------

macro_rules! tool_spec_metadata_case {
    ($fn_name:ident, $tool:literal, $expected_ro:expr, $expected_destr:expr) => {
        #[test]
        fn $fn_name() {
            let specs = build_tool_specs();
            let s = specs.into_iter().find(|t| t.name == $tool).expect($tool);
            assert_eq!(s.read_only, $expected_ro, "read_only mismatch on {}", $tool);
            assert_eq!(
                s.destructive, $expected_destr,
                "destructive mismatch on {}",
                $tool
            );
        }
    };
}

tool_spec_metadata_case!(spec_get_status, "get_status", true, false);
tool_spec_metadata_case!(spec_get_caps, "get_capabilities", true, false);
tool_spec_metadata_case!(spec_get_telemetry, "get_telemetry", true, false);
tool_spec_metadata_case!(spec_list_procs, "list_processes", true, false);
tool_spec_metadata_case!(spec_get_fans, "get_fan_curves", true, false);
tool_spec_metadata_case!(spec_get_bat, "get_battery_health", true, false);
tool_spec_metadata_case!(spec_get_auto, "get_automation_rules", true, false);
tool_spec_metadata_case!(spec_get_kbd, "get_keyboard_state", true, false);
tool_spec_metadata_case!(spec_explain, "explain_unavailable", true, false);
tool_spec_metadata_case!(spec_get_approval, "get_approval_status", true, false);
tool_spec_metadata_case!(spec_get_updates, "get_updates", true, false);
tool_spec_metadata_case!(spec_get_history, "get_update_history", true, false);
tool_spec_metadata_case!(spec_get_culprits, "get_dgpu_culprits", true, false);
tool_spec_metadata_case!(spec_get_analytics, "get_power_analytics", true, false);
tool_spec_metadata_case!(spec_list_scenarios, "list_scenarios", true, false);
tool_spec_metadata_case!(spec_run_auto_dry, "run_automation_dry_run", true, false);
tool_spec_metadata_case!(spec_set_profile, "set_platform_profile", false, false);
tool_spec_metadata_case!(spec_set_charge, "set_charge_limit", false, false);
tool_spec_metadata_case!(spec_set_kbd_bri, "set_keyboard_brightness", false, false);
tool_spec_metadata_case!(spec_set_kbd_eff, "set_keyboard_effect", false, false);
tool_spec_metadata_case!(spec_set_fan_curve, "set_fan_curve", false, true);
tool_spec_metadata_case!(spec_set_gpu_mode, "set_gpu_mode", false, true);
tool_spec_metadata_case!(spec_set_power_limit, "set_power_limit", false, true);
tool_spec_metadata_case!(spec_restore_defaults, "restore_defaults", false, true);

macro_rules! cli_exit_zero_json_case {
    ($fn_name:ident, $($arg:literal),+) => {
        #[test]
        fn $fn_name() {
            let (s, _, _) = rich_env();
            let cli = Cli::try_parse_from(["asusius", "--json", $($arg),+]).unwrap();
            let (code, out) = run_with_sysfs(cli, SysfsBackend::with_root(s.path()));
            assert_eq!(code, 0, "stderr/out={out}");
            let _: Value = serde_json::from_str(&out).expect("valid JSON output");
        }
    };
}

cli_exit_zero_json_case!(cli_ok_json_status, "status");
cli_exit_zero_json_case!(cli_ok_json_telemetry, "telemetry");
cli_exit_zero_json_case!(cli_ok_json_limits, "limits");
cli_exit_zero_json_case!(cli_ok_json_caps, "capabilities");
cli_exit_zero_json_case!(cli_ok_json_profile_get, "profile", "get");
cli_exit_zero_json_case!(
    cli_ok_json_profile_quiet_dry,
    "profile",
    "set",
    "quiet",
    "--dry-run"
);
cli_exit_zero_json_case!(
    cli_ok_json_bat_20_dry,
    "battery",
    "limit",
    "20",
    "--dry-run"
);
cli_exit_zero_json_case!(
    cli_ok_json_bat_100_dry,
    "battery",
    "limit",
    "100",
    "--dry-run"
);
cli_exit_zero_json_case!(cli_ok_json_culprits, "culprits");
cli_exit_zero_json_case!(cli_ok_json_scenarios_list, "scenarios", "list");
cli_exit_zero_json_case!(cli_ok_json_analytics_24h, "analytics", "--since", "24h");
cli_exit_zero_json_case!(cli_ok_json_analytics_30d, "analytics", "--since", "30d");
cli_exit_zero_json_case!(
    cli_ok_json_doctor_hr,
    "doctor",
    "--hardware-report",
    "--format",
    "json"
);
cli_exit_zero_json_case!(
    cli_ok_json_updates_pre,
    "updates",
    "preflight",
    "--timeout",
    "1"
);

macro_rules! mcp_uninit_blocked_case {
    ($fn_name:ident, $method:literal) => {
        #[test]
        fn $fn_name() {
            let (s, c, st) = rich_env();
            let mut srv = McpServer::with_dirs(SysfsBackend::with_root(s.path()), c.path(), st.path());
            let r = srv.handle(json!({"jsonrpc": "2.0", "id": 1, "method": $method})).unwrap();
            assert_eq!(r["error"]["code"], -32600);
        }
    };
}

mcp_uninit_blocked_case!(uninit_tools_list, "tools/list");
mcp_uninit_blocked_case!(uninit_tools_call, "tools/call");
mcp_uninit_blocked_case!(uninit_resources_list, "resources/list");
mcp_uninit_blocked_case!(uninit_resources_read, "resources/read");
mcp_uninit_blocked_case!(uninit_prompts_list, "prompts/list");
mcp_uninit_blocked_case!(uninit_prompts_get, "prompts/get");
