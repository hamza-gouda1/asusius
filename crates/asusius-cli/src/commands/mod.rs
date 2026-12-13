// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

pub mod agent_services;
pub mod power_auto_kbd;
pub mod updates;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use asusius_core::config::runtime_dir;
use asusius_core::ipc::{IpcOp, IpcRequest};

pub fn send_ipc_sync_to(sock: &std::path::Path, op: IpcOp, params: Value) -> Result<Value, String> {
    let stream = UnixStream::connect(sock)
        .map_err(|e| format!("cannot connect to {}: {e}", sock.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let req = IpcRequest {
        v: 1,
        id: "cli-req".into(),
        op,
        params,
    };
    let line = format!("{}\n", serde_json::to_string(&req).unwrap_or_default());
    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("ipc clone failed: {e}"))?;
    writer
        .write_all(line.as_bytes())
        .map_err(|e| format!("ipc write failed: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .map_err(|e| format!("ipc read failed: {e}"))?;
    let v: Value =
        serde_json::from_str(&resp_line).map_err(|e| format!("invalid daemon JSON: {e}"))?;
    if v.get("ok").and_then(|x| x.as_bool()) == Some(true) {
        Ok(v.get("data").cloned().unwrap_or_else(|| json!({})))
    } else {
        let msg = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or("daemon request failed");
        Err(msg.to_string())
    }
}

pub fn send_ipc_sync(op: IpcOp, params: Value) -> Result<Value, String> {
    send_ipc_sync_to(&runtime_dir().join("ipc.sock"), op, params)
}
