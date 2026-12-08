// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use asusius_cli::mcp_server::McpServer;
use asusius_sys::sysfs::SysfsBackend;
use serde_json::{json, Value};
use tempfile::tempdir;

fn repo_src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("src")
        .canonicalize()
        .unwrap()
}

#[test]
fn rust_mcp_preserves_every_python_mcp_tool_name_and_resource_uri() {
    let fake_dir = tempdir().unwrap();
    let cfg_dir = tempdir().unwrap();
    let st_dir = tempdir().unwrap();

    // Run Python MCP server over stdio
    let mut py = Command::new("python3")
        .args(["-m", "asusius", "mcp"])
        .env("PYTHONPATH", repo_src_dir())
        .env("ASUSIUS_FAKE_ROOT", fake_dir.path())
        .env("ASUSIUS_CONFIG_DIR", cfg_dir.path())
        .env("ASUSIUS_STATE_DIR", st_dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn python3 -m asusius mcp");

    {
        let stdin = py.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"parity"}}})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc":"2.0","id":3,"method":"resources/list"})
        )
        .unwrap();
    }
    let output = py.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "python mcp failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let py_msgs: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(py_msgs.len(), 3);

    let py_tools: BTreeSet<String> = py_msgs[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    let py_resources: BTreeSet<String> = py_msgs[2]["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap().to_string())
        .collect();

    // Run Rust MCP server in-process
    let mut rust_srv = McpServer::with_dirs(
        SysfsBackend::with_root(fake_dir.path()),
        cfg_dir.path(),
        st_dir.path(),
    );
    rust_srv
        .handle(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}))
        .unwrap();
    let r_tools_msg = rust_srv
        .handle(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
        .unwrap();
    let r_res_msg = rust_srv
        .handle(json!({"jsonrpc":"2.0","id":3,"method":"resources/list"}))
        .unwrap();

    let rust_tools: BTreeSet<String> = r_tools_msg["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    let rust_resources: BTreeSet<String> = r_res_msg["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap().to_string())
        .collect();

    for py_tool in &py_tools {
        assert!(
            rust_tools.contains(py_tool),
            "Rust MCP missing Python tool: {py_tool}"
        );
    }
    assert_eq!(py_resources, rust_resources);
}
