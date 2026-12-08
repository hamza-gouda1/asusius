// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;

use asusius_cli::mcp_server::{build_tool_specs, McpServer};
use asusius_cli::{run_with_sysfs, Cli};
use asusius_sys::sysfs::SysfsBackend;
use clap::Parser;
use serde_json::json;
use tempfile::tempdir;

fn make_srv() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    McpServer,
) {
    let sys_dir = tempdir().unwrap();
    let cfg_dir = tempdir().unwrap();
    let st_dir = tempdir().unwrap();
    let r = sys_dir.path();
    fs::create_dir_all(r.join("sys/firmware/acpi")).unwrap();
    fs::write(r.join("sys/firmware/acpi/platform_profile"), "balanced\n").unwrap();
    fs::write(
        r.join("sys/firmware/acpi/platform_profile_choices"),
        "quiet balanced performance\n",
    )
    .unwrap();
    fs::create_dir_all(r.join("sys/class/power_supply/BAT0")).unwrap();
    fs::write(
        r.join("sys/class/power_supply/BAT0/charge_control_end_threshold"),
        "80\n",
    )
    .unwrap();
    fs::write(
        r.join("sys/class/power_supply/BAT0/energy_full"),
        "80000000\n",
    )
    .unwrap();
    fs::write(
        r.join("sys/class/power_supply/BAT0/energy_full_design"),
        "90000000\n",
    )
    .unwrap();
    fs::create_dir_all(r.join("sys/class/leds/asus::kbd_backlight")).unwrap();
    fs::write(
        r.join("sys/class/leds/asus::kbd_backlight/brightness"),
        "2\n",
    )
    .unwrap();
    fs::write(
        r.join("sys/class/leds/asus::kbd_backlight/max_brightness"),
        "3\n",
    )
    .unwrap();

    let mut srv = McpServer::with_dirs(SysfsBackend::with_root(r), cfg_dir.path(), st_dir.path());
    srv.handle(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}));
    (sys_dir, cfg_dir, st_dir, srv)
}

macro_rules! mcp_read_tool_case {
    ($name:ident, $tool:expr, $args:tt) => {
        #[test]
        fn $name() {
            let (_s, _c, _st, mut srv) = make_srv();
            let resp = srv
                .handle(json!({
                    "jsonrpc": "2.0",
                    "id": 99,
                    "method": "tools/call",
                    "params": {"name": $tool, "arguments": json!($args)}
                }))
                .unwrap();
            assert!(!resp["result"]["isError"].as_bool().unwrap());
        }
    };
}

mcp_read_tool_case!(mcp_t_status, "get_status", {});
mcp_read_tool_case!(mcp_t_caps, "get_capabilities", {});
mcp_read_tool_case!(mcp_t_telemetry, "get_telemetry", {});
mcp_read_tool_case!(mcp_t_procs, "list_processes", {"limit": 3});
mcp_read_tool_case!(mcp_t_fans, "get_fan_curves", {});
mcp_read_tool_case!(mcp_t_battery, "get_battery_health", {});
mcp_read_tool_case!(mcp_t_auto, "get_automation_rules", {});
mcp_read_tool_case!(mcp_t_kbd, "get_keyboard_state", {});
mcp_read_tool_case!(mcp_t_explain, "explain_unavailable", {"feature": "power_limits"});
mcp_read_tool_case!(mcp_t_approval, "get_approval_status", {"approval_id": "0123456789abcdef"});
mcp_read_tool_case!(mcp_t_updates, "get_updates", {});
mcp_read_tool_case!(mcp_t_history, "get_update_history", {});
mcp_read_tool_case!(mcp_t_culprits, "get_dgpu_culprits", {});
mcp_read_tool_case!(mcp_t_analytics, "get_power_analytics", {});
mcp_read_tool_case!(mcp_t_scenarios, "list_scenarios", {});

#[test]
fn mcp_high_risk_tools_stay_blocked_without_high_risk_flag() {
    let (_s, cfg_dir, _st, mut srv) = make_srv();
    fs::write(
        cfg_dir.path().join("agent.json"),
        r#"{"version":1,"enabled":true,"level":"control-all","high_risk_tools":false}"#,
    )
    .unwrap();
    for tool in [
        "set_fan_curve",
        "set_gpu_mode",
        "set_power_limit",
        "restore_defaults",
    ] {
        let resp = srv
            .handle(json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {"name": tool, "arguments": {"dry_run": true}}
            }))
            .unwrap();
        assert!(resp["result"]["isError"].as_bool().unwrap());
    }
}

#[test]
fn mcp_all_24_tool_specs_have_unique_names_and_valid_schemas() {
    let specs = build_tool_specs();
    assert_eq!(specs.len(), 24);
    let mut names = std::collections::BTreeSet::new();
    for s in specs {
        assert!(names.insert(s.name));
        assert_eq!(s.schema["type"], "object");
        assert_eq!(s.schema["additionalProperties"], false);
    }
}

#[test]
fn cli_rejects_unknown_scenario_and_invalid_profile() {
    let sys_dir = tempdir().unwrap();
    let sys = SysfsBackend::with_root(sys_dir.path());
    let c1 = Cli::try_parse_from(["asusius", "scenarios", "show", "nonexistent"]).unwrap();
    assert_eq!(run_with_sysfs(c1, sys.clone()).0, 1);
    let c2 = Cli::try_parse_from(["asusius", "profile", "set", "bogus"]).unwrap();
    assert_eq!(run_with_sysfs(c2, sys).0, 1);
}
