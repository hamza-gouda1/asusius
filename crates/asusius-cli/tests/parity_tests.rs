// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::collections::BTreeSet;

use asusius_cli::mcp_server::McpServer;
use asusius_sys::sysfs::SysfsBackend;
use serde_json::{json, Value};
use tempfile::tempdir;

#[test]
fn rust_mcp_exposes_complete_canonical_tool_and_resource_catalog() {
    let fake_dir = tempdir().unwrap();
    let cfg_dir = tempdir().unwrap();
    let st_dir = tempdir().unwrap();

    let mut rust_srv = McpServer::with_dirs(
        SysfsBackend::with_root(fake_dir.path()),
        cfg_dir.path(),
        st_dir.path(),
    );
    rust_srv
        .handle(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "clientInfo": {"name": "contract"}}
        }))
        .unwrap();
    let r_tools_msg = rust_srv
        .handle(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .unwrap();
    let r_res_msg = rust_srv
        .handle(json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"}))
        .unwrap();

    let tools_arr = r_tools_msg["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_arr.len(), 24, "expected 24 canonical MCP tools");
    for tool in tools_arr {
        assert_eq!(
            tool["inputSchema"]["type"].as_str(),
            Some("object"),
            "tool {:?} inputSchema must be an object",
            tool["name"]
        );
    }

    let rust_tools: BTreeSet<String> = tools_arr
        .iter()
        .map(|t: &Value| t["name"].as_str().unwrap().to_string())
        .collect();
    let canonical_tools: BTreeSet<String> = [
        // Read (15)
        "get_status",
        "get_capabilities",
        "get_telemetry",
        "list_processes",
        "get_fan_curves",
        "get_battery_health",
        "get_automation_rules",
        "get_keyboard_state",
        "explain_unavailable",
        "get_approval_status",
        "get_updates",
        "get_update_history",
        "get_dgpu_culprits",
        "get_power_analytics",
        "list_scenarios",
        // Basic write (5)
        "set_platform_profile",
        "set_charge_limit",
        "set_keyboard_effect",
        "set_keyboard_brightness",
        "run_automation_dry_run",
        // High-risk write (4)
        "set_fan_curve",
        "set_gpu_mode",
        "set_power_limit",
        "restore_defaults",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(rust_tools, canonical_tools);

    let rust_resources: BTreeSet<String> = r_res_msg["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap().to_string())
        .collect();
    let canonical_resources: BTreeSet<String> = [
        "asusius://status",
        "asusius://capabilities",
        "asusius://docs/safety",
        "asusius://telemetry/summary",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(rust_resources, canonical_resources);
}
