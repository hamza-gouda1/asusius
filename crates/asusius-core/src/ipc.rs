// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

use crate::error::{AsusiusError, Result};

pub const IPC_VERSION: u32 = 1;
pub const MAX_CLIENT_LINE: usize = 64 * 1024;
pub const MAX_SERVER_LINE: usize = 1024 * 1024;
pub const CLIENT_CHANNEL_CAP: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcOp {
    Subscribe,
    Status,
    SetProfile,
    ApplyScenario,
    RestoreScenario,
    GetCulprits,
    GetAnalytics,
    DgpuSample,
    AutomationDryRun,
    Reload,
    Ping,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcRequest {
    pub v: u32,
    pub id: String,
    pub op: IpcOp,
    #[serde(default)]
    pub params: serde_json::Value,
}

impl IpcRequest {
    pub fn parse_line(line: &str) -> Result<Self> {
        if line.len() > MAX_CLIENT_LINE {
            return Err(AsusiusError::Validation(
                "IPC request exceeds 64 KiB line limit".into(),
            ));
        }
        let req: Self = serde_json::from_str(line)
            .map_err(|e| AsusiusError::Validation(format!("invalid IPC JSON: {e}")))?;
        req.validate()?;
        Ok(req)
    }

    pub fn validate(&self) -> Result<()> {
        if self.v != IPC_VERSION {
            return Err(AsusiusError::Validation(format!(
                "unsupported IPC version {} (expected {IPC_VERSION})",
                self.v
            )));
        }
        if self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(AsusiusError::Validation(
                "IPC id must be 1..=64 ASCII [A-Za-z0-9_-] characters".into(),
            ));
        }
        if !self.params.is_null() && !self.params.is_object() {
            return Err(AsusiusError::Validation(
                "IPC params must be an object or null".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcResponse {
    pub v: u32,
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<IpcError>,
}

impl IpcResponse {
    pub fn ok(id: impl Into<String>, data: serde_json::Value) -> Self {
        Self {
            v: IPC_VERSION,
            id: id.into(),
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn err(id: impl Into<String>, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            v: IPC_VERSION,
            id: id.into(),
            ok: false,
            data: None,
            error: Some(IpcError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }

    pub fn to_ndjson(&self) -> Result<String> {
        let mut s = serde_json::to_string(self)
            .map_err(|e| AsusiusError::Validation(format!("IPC serialize failed: {e}")))?;
        if s.len() >= MAX_SERVER_LINE {
            return Err(AsusiusError::Validation(
                "IPC server frame exceeds 1 MiB limit".into(),
            ));
        }
        s.push('\n');
        Ok(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcEventKind {
    ProfileChanged,
    StateUpdated,
    ScenarioChanged,
    CulpritsChanged,
    UpdatesChanged,
    EffectsChanged,
    DaemonStopping,
    SubscriptionLagged,
    TouchpadGesture,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcEvent {
    pub v: u32,
    pub event: IpcEventKind,
    pub ts: f64,
    pub data: serde_json::Value,
}

impl IpcEvent {
    pub fn new(event: IpcEventKind, ts: f64, data: serde_json::Value) -> Self {
        Self {
            v: IPC_VERSION,
            event,
            ts,
            data,
        }
    }

    pub fn to_ndjson(&self) -> Result<String> {
        let mut s = serde_json::to_string(self)
            .map_err(|e| AsusiusError::Validation(format!("IPC event serialize failed: {e}")))?;
        if s.len() >= MAX_SERVER_LINE {
            return Err(AsusiusError::Validation(
                "IPC event frame exceeds 1 MiB limit".into(),
            ));
        }
        s.push('\n');
        Ok(s)
    }
}
