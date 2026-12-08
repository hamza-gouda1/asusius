// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::state_dir;
use crate::error::{AsusiusError, Result};

pub const MCP_SERVER_NAME: &str = "asusius";
pub const MCP_LATEST_PROTOCOL: &str = "2025-06-18";
pub const MCP_SUPPORTED_PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
pub const MCP_MAX_LINE_BYTES: usize = 1 << 20;
pub const MAX_ARGS_BYTES: usize = 8 * 1024;
pub const GLOBAL_RATE_PER_MIN: usize = 120;

pub const JSONRPC_PARSE_ERROR: i64 = -32700;
pub const JSONRPC_INVALID_REQUEST: i64 = -32600;
pub const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;
pub const JSONRPC_INTERNAL_ERROR: i64 = -32603;
pub const JSONRPC_RESOURCE_NOT_FOUND: i64 = -32002;

pub const PENDING_TTL_S: f64 = 600.0;
pub const APPROVED_TTL_S: f64 = 300.0;
pub const MAX_PENDING_APPROVALS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccessLevel {
    None,
    Read,
    ControlBasic,
    ControlAll,
}

impl AccessLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::ControlBasic => "control-basic",
            Self::ControlAll => "control-all",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text.trim() {
            "none" => Ok(Self::None),
            "read" => Ok(Self::Read),
            "control-basic" => Ok(Self::ControlBasic),
            "control-all" => Ok(Self::ControlAll),
            _ => Err(AsusiusError::Validation(format!(
                "unknown access level {text:?}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolTier {
    Read,
    Basic,
    High,
}

impl ToolTier {
    pub fn required_level(self) -> AccessLevel {
        match self {
            Self::Read => AccessLevel::Read,
            Self::Basic => AccessLevel::ControlBasic,
            Self::High => AccessLevel::ControlAll,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StandingGrant {
    pub level: AccessLevel,
    pub granted_at: f64,
    pub expires_at: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentAccess {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_read_level")]
    pub level: AccessLevel,
    #[serde(default)]
    pub high_risk_tools: bool,
    #[serde(default)]
    pub standing_grant: Option<StandingGrant>,
    #[serde(default = "default_true")]
    pub notifications: bool,
    #[serde(default)]
    pub revoked_at: Option<f64>,
    #[serde(skip)]
    pub error: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_read_level() -> AccessLevel {
    AccessLevel::Read
}

impl Default for AgentAccess {
    fn default() -> Self {
        Self {
            enabled: true,
            level: AccessLevel::Read,
            high_risk_tools: false,
            standing_grant: None,
            notifications: true,
            revoked_at: None,
            error: None,
        }
    }
}

impl AgentAccess {
    /// Fail-closed policy loader matching `agent.policy.load_access`.
    pub fn load_or_default(path: &Path) -> Self {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                return Self {
                    enabled: false,
                    level: AccessLevel::None,
                    error: Some(e.to_string()),
                    ..Self::default()
                }
            }
        };
        let raw: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                return Self {
                    enabled: false,
                    level: AccessLevel::None,
                    error: Some(format!("invalid JSON: {e}")),
                    ..Self::default()
                }
            }
        };
        let Some(obj) = raw.as_object() else {
            return Self {
                enabled: false,
                level: AccessLevel::None,
                error: Some("agent.json: expected an object".into()),
                ..Self::default()
            };
        };
        let allowed = [
            "version",
            "enabled",
            "level",
            "high_risk_tools",
            "standing_grant",
            "notifications",
            "revoked_at",
        ];
        if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
            return Self {
                enabled: false,
                level: AccessLevel::None,
                error: Some("agent.json: unknown keys".into()),
                ..Self::default()
            };
        }
        if let Some(ver) = obj.get("version").and_then(|v| v.as_u64()) {
            if ver != 1 {
                return Self {
                    enabled: false,
                    level: AccessLevel::None,
                    error: Some(format!("agent.json: unsupported version {ver}")),
                    ..Self::default()
                };
            }
        }
        match serde_json::from_value::<Self>(raw) {
            Ok(mut acc) => {
                if let Some(g) = &acc.standing_grant {
                    if !matches!(g.level, AccessLevel::ControlBasic | AccessLevel::ControlAll)
                        || !g.granted_at.is_finite()
                        || !g.expires_at.is_finite()
                        || g.expires_at < g.granted_at
                        || g.expires_at - g.granted_at > 86401.0
                    {
                        acc.enabled = false;
                        acc.level = AccessLevel::None;
                        acc.error = Some("agent.json: invalid standing_grant".into());
                    }
                }
                acc
            }
            Err(e) => Self {
                enabled: false,
                level: AccessLevel::None,
                error: Some(e.to_string()),
                ..Self::default()
            },
        }
    }

    pub fn active_standing(&self, now: f64) -> Option<&StandingGrant> {
        if !self.enabled {
            return None;
        }
        self.standing_grant
            .as_ref()
            .filter(|g| g.granted_at <= now && now < g.expires_at)
    }

    pub fn effective_level(&self, now: f64) -> AccessLevel {
        if !self.enabled || self.error.is_some() {
            return AccessLevel::None;
        }
        if let Some(g) = self.active_standing(now) {
            if g.level > self.level {
                return g.level;
            }
        }
        self.level
    }

    pub fn allows(&self, tier: ToolTier, now: f64) -> bool {
        if tier == ToolTier::High && !self.high_risk_tools {
            return false;
        }
        self.effective_level(now) >= tier.required_level()
    }

    pub fn pre_approved(&self, tier: ToolTier, now: f64) -> bool {
        tier == ToolTier::Basic
            && self
                .active_standing(now)
                .map(|g| g.level >= AccessLevel::ControlBasic)
                .unwrap_or(false)
    }
}

/// Deterministic SHA-256 hash matching `agent.approvals.params_hash`.
pub fn params_hash(tool: &str, params: &serde_json::Value) -> String {
    let canonical = canonicalize_json(params);
    let wrapper = serde_json::json!({
        "params": canonical,
        "tool": tool,
    });
    let blob = serde_json::to_string(&wrapper).unwrap_or_default();
    let digest = Sha256::digest(blob.as_bytes());
    hex::encode(digest)
}

fn canonicalize_json(val: &serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Object(map) => {
            let mut sorted: BTreeMap<String, serde_json::Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let out: serde_json::Map<String, serde_json::Value> = sorted.into_iter().collect();
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(canonicalize_json).collect())
        }
        _ => val.clone(),
    }
}

#[derive(Debug, Clone, Default)]
pub struct RateLimiter {
    global_per_min: usize,
    hits: BTreeMap<String, VecDeque<f64>>,
}

impl RateLimiter {
    pub fn new(global_per_min: usize) -> Self {
        Self {
            global_per_min,
            hits: BTreeMap::new(),
        }
    }

    pub fn check(&mut self, key: &str, per_min: usize, now: f64) -> Option<f64> {
        let mut max_wait: Option<f64> = None;
        for (k, limit) in [(key, per_min), ("*", self.global_per_min)] {
            let q = self.hits.entry(k.to_string()).or_default();
            while let Some(&front) = q.front() {
                if now - front >= 60.0 {
                    q.pop_front();
                } else {
                    break;
                }
            }
            if q.len() >= limit {
                if let Some(&front) = q.front() {
                    let wait = (60.0 - (now - front)).max(0.0);
                    max_wait = Some(max_wait.map(|w| w.max(wait)).unwrap_or(wait));
                }
            }
        }
        if let Some(wait) = max_wait {
            return Some((wait * 10.0).round() / 10.0);
        }
        self.hits.entry(key.to_string()).or_default().push_back(now);
        self.hits.entry("*".to_string()).or_default().push_back(now);
        None
    }
}

pub fn approvals_path() -> PathBuf {
    state_dir().join("agent-approvals.json")
}
