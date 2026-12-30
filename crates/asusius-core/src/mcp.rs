// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{config_dir, state_dir, write_json_atomic};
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

    pub fn save(&self, path: &Path) -> Result<()> {
        #[derive(Serialize)]
        struct AgentAccessFile<'a> {
            version: u32,
            #[serde(flatten)]
            access: &'a AgentAccess,
        }
        write_json_atomic(
            path,
            &AgentAccessFile {
                version: 1,
                access: self,
            },
            false,
        )
    }

    pub fn grant_standing(
        &mut self,
        level: AccessLevel,
        duration_s: f64,
        now_s: f64,
    ) -> Result<()> {
        if !matches!(level, AccessLevel::ControlBasic | AccessLevel::ControlAll) {
            return Err(AsusiusError::Validation(
                "standing grant requires control-basic or control-all".into(),
            ));
        }
        if !duration_s.is_finite() || !(1.0..=86400.0).contains(&duration_s) {
            return Err(AsusiusError::Validation(format!(
                "standing grant duration {duration_s} outside 1..=86400s"
            )));
        }
        self.enabled = true;
        self.standing_grant = Some(StandingGrant {
            level,
            granted_at: now_s,
            expires_at: now_s + duration_s,
        });
        Ok(())
    }

    pub fn revoke_all(&mut self, now_s: f64) {
        self.enabled = false;
        self.level = AccessLevel::None;
        self.high_risk_tools = false;
        self.standing_grant = None;
        self.revoked_at = Some(now_s);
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

pub fn access_path() -> PathBuf {
    config_dir().join("agent.json")
}

pub fn audit_path() -> PathBuf {
    state_dir().join("agent-audit.log")
}

pub fn cancel_all_pending(path: &Path, now_s: f64) -> Result<usize> {
    let mut q = load_approvals_file(path);
    expire_approvals(&mut q, now_s);
    let mut cancelled = 0usize;
    for r in &mut q.requests {
        if r.status == "pending" {
            r.status = "cancelled".into();
            r.decided_at = Some(now_s);
            r.decided_by = Some("owner".into());
            cancelled += 1;
        }
    }
    save_approvals_file(path, &q)?;
    Ok(cancelled)
}

pub fn append_owner_audit(
    path: &Path,
    action: &str,
    decision: &str,
    params: serde_json::Value,
    result: serde_json::Value,
    now_s: f64,
) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    if let Some(parent) = path.parent() {
        crate::config::prepare_private_dir(parent)?;
    }
    let line = serde_json::json!({
        "ts": now_s,
        "client": "owner",
        "kind": "owner",
        "tool": action,
        "decision": decision,
        "params": params,
        "result": result,
    });
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .mode(0o600)
        .open(path)?;
    writeln!(f, "{line}")?;
    Ok(())
}

pub fn revoke_all_and_cancel(
    access_p: &Path,
    approvals_p: &Path,
    audit_p: &Path,
    now_s: f64,
) -> Result<usize> {
    let mut acc = AgentAccess::load_or_default(access_p);
    acc.revoke_all(now_s);
    acc.save(access_p)?;
    let cancelled = cancel_all_pending(approvals_p, now_s)?;
    let _ = append_owner_audit(
        audit_p,
        "revoke_all",
        "revoked",
        serde_json::json!({}),
        serde_json::json!({"cancelled_pending": cancelled}),
        now_s,
    );
    Ok(cancelled)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalEntry {
    pub id: String,
    pub tool: String,
    pub tier: String,
    pub params: serde_json::Value,
    pub params_hash: String,
    pub summary: String,
    pub reason: String,
    pub client: String,
    pub session: String,
    pub created_at: f64,
    pub expires_at: f64,
    pub status: String,
    pub decided_at: Option<f64>,
    pub decided_by: Option<String>,
    pub use_by: Option<f64>,
    pub used_at: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ApprovalQueueFile {
    pub version: u32,
    pub requests: Vec<ApprovalEntry>,
}

pub fn load_approvals_file(path: &Path) -> ApprovalQueueFile {
    fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<ApprovalQueueFile>(&t).ok())
        .unwrap_or(ApprovalQueueFile {
            version: 1,
            requests: Vec::new(),
        })
}

pub fn save_approvals_file(path: &Path, q: &ApprovalQueueFile) -> Result<()> {
    write_json_atomic(path, q, false)
}

pub fn expire_approvals(q: &mut ApprovalQueueFile, now_s: f64) {
    for r in &mut q.requests {
        if (r.status == "pending" && now_s >= r.expires_at)
            || (r.status == "approved" && r.use_by.map(|u| now_s >= u).unwrap_or(false))
        {
            r.status = "expired".into();
        }
    }
}

pub fn decide_approval(path: &Path, id: &str, approve: bool, now_s: f64) -> Result<ApprovalEntry> {
    let mut q = load_approvals_file(path);
    expire_approvals(&mut q, now_s);
    let idx = q
        .requests
        .iter()
        .position(|r| r.id == id)
        .ok_or_else(|| AsusiusError::Validation(format!("unknown approval_id {id}")))?;
    if q.requests[idx].status != "pending" {
        return Err(AsusiusError::Validation(format!(
            "approval {id} is already {}",
            q.requests[idx].status
        )));
    }
    let entry = &mut q.requests[idx];
    entry.decided_at = Some(now_s);
    entry.decided_by = Some("user".into());
    if approve {
        entry.status = "approved".into();
        entry.use_by = Some(now_s + APPROVED_TTL_S);
    } else {
        entry.status = "denied".into();
        entry.use_by = None;
    }
    let decided = entry.clone();
    save_approvals_file(path, &q)?;
    Ok(decided)
}

pub fn recent_audit(path: &Path, limit: usize) -> Vec<serde_json::Value> {
    if limit == 0 {
        return Vec::new();
    }
    let read_file_lines = |p: &Path, ring: &mut VecDeque<serde_json::Value>| {
        let Ok(f) = fs::File::open(p) else {
            return;
        };
        let reader = BufReader::new(f);
        for line in reader.lines().map_while(|l| l.ok()) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if ring.len() >= limit {
                    ring.pop_front();
                }
                ring.push_back(val);
            }
        }
    };
    let mut ring: VecDeque<serde_json::Value> = VecDeque::with_capacity(limit.min(256));
    read_file_lines(path, &mut ring);
    if ring.is_empty() && path.file_name().and_then(|s| s.to_str()) == Some("agent-audit.log") {
        let legacy = path.with_file_name("agent-audit.jsonl");
        if legacy.is_file() {
            read_file_lines(&legacy, &mut ring);
        }
    }
    ring.into_iter().rev().collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentStoreSnapshot {
    pub access: AgentAccess,
    pub pending: Vec<ApprovalEntry>,
    pub audit: Vec<serde_json::Value>,
}

impl AgentStoreSnapshot {
    pub fn load(access_p: &Path, approvals_p: &Path, audit_p: &Path, now_s: f64) -> Self {
        let access = AgentAccess::load_or_default(access_p);
        let mut q = load_approvals_file(approvals_p);
        expire_approvals(&mut q, now_s);
        let pending = q
            .requests
            .into_iter()
            .filter(|r| r.status == "pending")
            .collect();
        let audit = recent_audit(audit_p, 50);
        Self {
            access,
            pending,
            audit,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentStoreWatcher {
    access_path: PathBuf,
    approvals_path: PathBuf,
    audit_path: PathBuf,
    last_sigs: [(Option<SystemTime>, u64); 3],
    initialized: bool,
}

impl AgentStoreWatcher {
    pub fn new(access_path: PathBuf, approvals_path: PathBuf, audit_path: PathBuf) -> Self {
        Self {
            access_path,
            approvals_path,
            audit_path,
            last_sigs: [(None, 0); 3],
            initialized: false,
        }
    }

    pub fn from_defaults() -> Self {
        Self::new(access_path(), approvals_path(), audit_path())
    }

    fn sig(p: &Path) -> (Option<SystemTime>, u64) {
        match fs::metadata(p) {
            Ok(m) => (m.modified().ok(), m.len()),
            Err(_) => (None, 0),
        }
    }

    pub fn poll_if_changed(&mut self, force: bool, now_s: f64) -> Option<AgentStoreSnapshot> {
        let cur = [
            Self::sig(&self.access_path),
            Self::sig(&self.approvals_path),
            Self::sig(&self.audit_path),
        ];
        if !force && self.initialized && cur == self.last_sigs {
            return None;
        }
        self.last_sigs = cur;
        self.initialized = true;
        Some(AgentStoreSnapshot::load(
            &self.access_path,
            &self.approvals_path,
            &self.audit_path,
            now_s,
        ))
    }
}
