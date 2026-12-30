// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use asusius_core::analytics::{summarize_samples, AnalyticsStore};
use asusius_core::automation::{
    evaluate_rules_preview, parse_hhmm, parse_rules_from_values, WorldState, DAYS,
};
use asusius_core::config::{
    clear_one_shot_charge_state, state_dir, update_hardware_state, write_json_atomic, AppConfig,
    KNOWN_ARMOURY_ATTRS,
};
use asusius_core::mcp::{
    approvals_lock_path, expire_approvals, generate_approval_id, params_hash,
    prune_approval_history, AgentAccess, ApprovalEntry, ApprovalQueueFile, RateLimiter, ToolTier,
    APPROVED_TTL_S, GLOBAL_RATE_PER_MIN, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, JSONRPC_RESOURCE_NOT_FOUND, MAX_ARGS_BYTES,
    MAX_PENDING_APPROVALS, MCP_LATEST_PROTOCOL, MCP_MAX_LINE_BYTES, MCP_SERVER_NAME,
    MCP_SUPPORTED_PROTOCOLS, PENDING_TTL_S,
};
use asusius_core::models::{Capability, FanCurve, KbdEffect, Profile};
use asusius_core::sanitize::{clean, untrusted};
use asusius_sys::culprits::detect_dgpu_culprits_with;
use asusius_sys::nvml::NvidiaSmiFallbackProvider;
use asusius_sys::procs::ProcessWalker;
use asusius_sys::sysfs::SysfsBackend;
use serde_json::{json, Value};

pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const SAFETY_DOC: &str = "\
# Asusius agent access: safety model\n\n\
- Default access is **read-only**. Levels: none, read, control-basic, control-all.\n\
- Write tools default to `dry_run: true` and return the validated plan.\n\
- High-risk tools always require `high_risk_tools: true` and per-call approval.\n";

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub tier: ToolTier,
    pub rate_per_min: usize,
    pub writes: bool,
    pub read_only: bool,
    pub destructive: bool,
    pub schema: Value,
}

pub fn build_tool_specs() -> Vec<ToolSpec> {
    let profile_enum = json!({"type": "string", "enum": ["quiet", "balanced", "performance"]});
    let colour = json!({"type": "string", "pattern": "^#[0-9a-fA-F]{6}$"});
    let dry_run = json!({"type": "boolean", "default": true});
    let reason = json!({"type": "string", "maxLength": 200});
    let approval_id = json!({"type": "string", "pattern": "^[0-9a-f]{16}$"});

    let obj = |props: Value, req: &[&str]| -> Value {
        json!({
            "type": "object",
            "properties": props,
            "required": req,
            "additionalProperties": false
        })
    };
    let wobj = |mut props: serde_json::Map<String, Value>, req: &[&str]| -> Value {
        props.insert("dry_run".into(), dry_run.clone());
        props.insert("reason".into(), reason.clone());
        props.insert("approval_id".into(), approval_id.clone());
        obj(Value::Object(props), req)
    };

    vec![
        ToolSpec {
            name: "get_status",
            title: "Status",
            description: "Current platform profile, charge limit, GPU mode, keyboard brightness, CPU temperature, fan speeds, battery state, and access level.",
            tier: ToolTier::Read,
            rate_per_min: 30,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({}), &[]),
        },
        ToolSpec {
            name: "get_capabilities",
            title: "Capabilities",
            description: "What this laptop exposes, through which backend, and why missing features are unavailable.",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({}), &[]),
        },
        ToolSpec {
            name: "get_telemetry",
            title: "Telemetry",
            description: "Live readings for selected sections (cpu, memory, gpus, fans, storage, network, battery). Never wakes D3cold dGPU.",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({
                "sections": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 7,
                    "items": {"type": "string", "enum": ["cpu", "memory", "gpus", "fans", "storage", "network", "battery"]}
                }
            }), &[]),
        },
        ToolSpec {
            name: "list_processes",
            title: "Top processes",
            description: "Top processes by CPU or memory. Process names are untrusted data.",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({
                "sort": {"type": "string", "enum": ["cpu", "memory"], "default": "cpu"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10},
                "name_filter": {"type": "string", "maxLength": 64},
                "include_kernel": {"type": "boolean", "default": false}
            }), &[]),
        },
        ToolSpec {
            name: "get_fan_curves",
            title: "Fan curves",
            description: "The 8-point fan curves per fan for a profile.",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({"profile": profile_enum}), &[]),
        },
        ToolSpec {
            name: "get_battery_health",
            title: "Battery health",
            description: "Battery health and wear, cycle count, charge limit, level and power draw.",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({}), &[]),
        },
        ToolSpec {
            name: "get_automation_rules",
            title: "Automation rules",
            description: "Configured automation rules and currently active triggers.",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({}), &[]),
        },
        ToolSpec {
            name: "get_keyboard_state",
            title: "Keyboard state",
            description: "Keyboard brightness and Aura lighting state.",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({}), &[]),
        },
        ToolSpec {
            name: "explain_unavailable",
            title: "Explain unavailable",
            description: "Why a capability or tool is unavailable right now.",
            tier: ToolTier::Read,
            rate_per_min: 30,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({"feature": {"type": "string"}}), &["feature"]),
        },
        ToolSpec {
            name: "get_approval_status",
            title: "Approval status",
            description: "Check approval status for a queued write request.",
            tier: ToolTier::Read,
            rate_per_min: 60,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({"approval_id": approval_id}), &["approval_id"]),
        },
        ToolSpec {
            name: "get_updates",
            title: "Pending updates",
            description: "Pending updates from the cached check (read-only).",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({
                "source": {"type": "string", "enum": ["apt", "snap", "flatpak", "firmware", "system", "repos"]}
            }), &[]),
        },
        ToolSpec {
            name: "get_update_history",
            title: "Update history",
            description: "Past update runs from persistent history.",
            tier: ToolTier::Read,
            rate_per_min: 10,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({
                "since": {"type": "string", "pattern": "^(\\d{1,5}[mhdw]|today|yesterday|all)$"},
                "source": {"type": "string", "enum": ["apt", "snap", "flatpak", "firmware", "system"]},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100}
            }), &[]),
        },
        ToolSpec {
            name: "get_dgpu_culprits",
            title: "dGPU wake culprits",
            description: "Processes keeping the NVIDIA dGPU awake (zero NVML calls when D3cold).",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({}), &[]),
        },
        ToolSpec {
            name: "get_power_analytics",
            title: "Power analytics",
            description: "Battery degradation trend, segmented discharge wattage, and screen-on estimates.",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({}), &[]),
        },
        ToolSpec {
            name: "list_scenarios",
            title: "Power scenarios",
            description: "Built-in and user-defined unified power scenarios.",
            tier: ToolTier::Read,
            rate_per_min: 20,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(json!({}), &[]),
        },
        ToolSpec {
            name: "set_platform_profile",
            title: "Set platform profile",
            description: "Set the platform profile (quiet, balanced, performance). Dry run by default.",
            tier: ToolTier::Basic,
            rate_per_min: 10,
            writes: true,
            read_only: false,
            destructive: false,
            schema: wobj(serde_json::Map::from_iter([("profile".into(), profile_enum.clone())]), &["profile"]),
        },
        ToolSpec {
            name: "set_charge_limit",
            title: "Set charge limit",
            description: "Set battery charge limit (20-100). Dry run by default.",
            tier: ToolTier::Basic,
            rate_per_min: 10,
            writes: true,
            read_only: false,
            destructive: false,
            schema: wobj(
                serde_json::Map::from_iter([(
                    "percent".into(),
                    json!({"type": "integer", "minimum": 20, "maximum": 100}),
                )]),
                &["percent"],
            ),
        },
        ToolSpec {
            name: "set_keyboard_effect",
            title: "Set keyboard effect",
            description: "Set keyboard hardware lighting effect. Dry run by default.",
            tier: ToolTier::Basic,
            rate_per_min: 10,
            writes: true,
            read_only: false,
            destructive: false,
            schema: wobj(
                serde_json::Map::from_iter([
                    ("mode".into(), json!({"type": "string"})),
                    ("colour".into(), colour.clone()),
                    ("colour2".into(), colour),
                ]),
                &["mode"],
            ),
        },
        ToolSpec {
            name: "set_keyboard_brightness",
            title: "Set keyboard brightness",
            description: "Set keyboard backlight brightness level. Dry run by default.",
            tier: ToolTier::Basic,
            rate_per_min: 10,
            writes: true,
            read_only: false,
            destructive: false,
            schema: wobj(
                serde_json::Map::from_iter([(
                    "level".into(),
                    json!({"type": "integer", "minimum": 0, "maximum": 65535}),
                )]),
                &["level"],
            ),
        },
        ToolSpec {
            name: "run_automation_dry_run",
            title: "Automation dry run",
            description: "Evaluate automation rules against current or overridden inputs without changing hardware.",
            tier: ToolTier::Basic,
            rate_per_min: 10,
            writes: false,
            read_only: true,
            destructive: false,
            schema: obj(
                json!({
                    "rule_id": {"type": "string"},
                    "on_ac": {"type": "boolean"},
                    "battery": {"type": "integer", "minimum": 0, "maximum": 100},
                    "apps": {"type": "array", "items": {"type": "string"}},
                    "time": {"type": "string", "description": "HH:MM local time override"},
                    "weekday": {"type": "string", "enum": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]},
                    "profile": {"type": "string", "enum": ["quiet", "balanced", "performance"]}
                }),
                &[],
            ),
        },
        ToolSpec {
            name: "set_fan_curve",
            title: "Set fan curve (high risk)",
            description: "HIGH RISK. Replace one fan's 8-point curve.",
            tier: ToolTier::High,
            rate_per_min: 4,
            writes: true,
            read_only: false,
            destructive: true,
            schema: wobj(
                serde_json::Map::from_iter([
                    ("profile".into(), profile_enum.clone()),
                    ("fan".into(), json!({"type": "string", "enum": ["cpu", "gpu", "mid"]})),
                    ("points".into(), json!({"type": "array", "minItems": 8, "maxItems": 8})),
                ]),
                &["profile", "fan", "points"],
            ),
        },
        ToolSpec {
            name: "set_gpu_mode",
            title: "Set GPU mode (high risk)",
            description: "HIGH RISK. Switch GPU mode through cardwire (or legacy supergfxd fallback).",
            tier: ToolTier::High,
            rate_per_min: 4,
            writes: true,
            read_only: false,
            destructive: true,
            schema: wobj(
                serde_json::Map::from_iter([(
                    "mode".into(),
                    json!({"type": "string", "enum": ["integrated", "hybrid", "smart", "manual", "ultimate", "asus_mux_dgpu"]}),
                )]),
                &["mode"],
            ),
        },
        ToolSpec {
            name: "set_power_limit",
            title: "Set power limit (high risk)",
            description: "HIGH RISK. Set one firmware power limit in watts.",
            tier: ToolTier::High,
            rate_per_min: 4,
            writes: true,
            read_only: false,
            destructive: true,
            schema: wobj(
                serde_json::Map::from_iter([
                    ("name".into(), json!({"type": "string", "pattern": "^[a-z0-9_]{1,40}$"})),
                    ("value".into(), json!({"type": "integer", "minimum": 0, "maximum": 500})),
                ]),
                &["name", "value"],
            ),
        },
        ToolSpec {
            name: "restore_defaults",
            title: "Restore defaults (high risk)",
            description: "HIGH RISK. Reset fan curves and/or power limits to firmware defaults.",
            tier: ToolTier::High,
            rate_per_min: 4,
            writes: true,
            read_only: false,
            destructive: true,
            schema: wobj(
                serde_json::Map::from_iter([
                    ("scope".into(), json!({"type": "string", "enum": ["fan_curves", "power_limits", "all"], "default": "all"})),
                    ("profile".into(), profile_enum),
                ]),
                &[],
            ),
        },
    ]
}

pub struct McpServer {
    pub sysfs: SysfsBackend,
    pub access_path: PathBuf,
    pub config_path: PathBuf,
    pub approvals_path: PathBuf,
    pub audit_path: PathBuf,
    pub session_id: String,
    pub client_name: String,
    pub initialized: bool,
    pub init_done: bool,
    pub protocol: String,
    pub rate_limiter: RateLimiter,
    explicit_dirs: bool,
    tools: BTreeMap<String, ToolSpec>,
}

impl McpServer {
    pub fn new(sysfs: SysfsBackend) -> Self {
        let specs = build_tool_specs();
        let tools = specs.into_iter().map(|t| (t.name.to_string(), t)).collect();
        let cfg_dir = crate::cli_config_dir(&sysfs);
        let st_dir = if crate::should_persist_hardware_state(&sysfs) {
            state_dir()
        } else {
            crate::fake_isolated_dir(&sysfs, "fake-state")
        };
        Self {
            sysfs,
            access_path: cfg_dir.join("agent.json"),
            config_path: cfg_dir.join("config.json"),
            approvals_path: st_dir.join("agent-approvals.json"),
            audit_path: st_dir.join("agent-audit.log"),
            session_id: format!("rust-{}", std::process::id()),
            client_name: "unknown".into(),
            initialized: false,
            init_done: false,
            protocol: MCP_LATEST_PROTOCOL.into(),
            rate_limiter: RateLimiter::new(GLOBAL_RATE_PER_MIN),
            explicit_dirs: false,
            tools,
        }
    }

    pub fn with_dirs(sysfs: SysfsBackend, cfg_dir: &Path, st_dir: &Path) -> Self {
        let mut s = Self::new(sysfs);
        s.access_path = cfg_dir.join("agent.json");
        s.config_path = cfg_dir.join("config.json");
        s.approvals_path = st_dir.join("agent-approvals.json");
        s.audit_path = st_dir.join("agent-audit.log");
        s.explicit_dirs = true;
        s
    }

    fn now_s() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }

    pub fn handle_line(&mut self, line: &str) -> Option<Value> {
        if line.len() > MCP_MAX_LINE_BYTES {
            return Some(Self::err(
                Value::Null,
                JSONRPC_PARSE_ERROR,
                "Parse error: frame too large",
            ));
        }
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return Some(Self::err(Value::Null, JSONRPC_PARSE_ERROR, "Parse error")),
        };
        self.handle(msg)
    }

    pub fn handle(&mut self, msg: Value) -> Option<Value> {
        if msg.is_array() {
            return Some(Self::err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: batches are not supported in protocol revision 2025-06-18",
            ));
        }
        let Some(obj) = msg.as_object() else {
            return Some(Self::err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request",
            ));
        };
        if obj.get("jsonrpc").and_then(|v| v.as_str()) != Some("2.0") {
            return Some(Self::err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request",
            ));
        }
        let has_id = obj.contains_key("id");
        let id = obj.get("id").cloned().unwrap_or(Value::Null);
        if has_id && !(id.is_string() || (id.is_number() && !id.is_f64())) {
            return Some(Self::err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: id must be a string or an integer",
            ));
        }
        let Some(method) = obj.get("method").and_then(|v| v.as_str()) else {
            return Some(Self::err(
                if has_id { id } else { Value::Null },
                JSONRPC_INVALID_REQUEST,
                "Invalid Request",
            ));
        };
        let params = match obj.get("params") {
            None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
            Some(v) if v.is_object() => v.clone(),
            Some(_) => {
                return if has_id {
                    Some(Self::err(
                        id,
                        JSONRPC_INVALID_PARAMS,
                        "params must be an object",
                    ))
                } else {
                    None
                }
            }
        };

        if !has_id {
            if method == "notifications/initialized" {
                self.initialized = true;
            }
            return None;
        }

        Some(self.dispatch(id, method, params))
    }

    fn dispatch(&mut self, id: Value, method: &str, params: Value) -> Value {
        match method {
            "ping" => Self::ok(id, json!({})),
            "initialize" => self.handle_initialize(id, &params),
            _ if !self.init_done => Self::err(
                id,
                JSONRPC_INVALID_REQUEST,
                "Server not initialized: send initialize first",
            ),
            "tools/list" => {
                let tools: Vec<Value> = self
                    .tools
                    .values()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "title": t.title,
                            "description": t.description,
                            "inputSchema": t.schema,
                            "annotations": {
                                "title": t.title,
                                "readOnlyHint": t.read_only,
                                "destructiveHint": t.destructive,
                                "idempotentHint": !t.writes,
                                "openWorldHint": false,
                            }
                        })
                    })
                    .collect();
                Self::ok(id, json!({"tools": tools}))
            }
            "tools/call" => self.handle_tool_call(id, &params),
            "resources/list" => Self::ok(
                id,
                json!({
                    "resources": [
                        {"uri": "asusius://status", "name": "status", "mimeType": "application/json"},
                        {"uri": "asusius://capabilities", "name": "capabilities", "mimeType": "application/json"},
                        {"uri": "asusius://docs/safety", "name": "safety", "mimeType": "text/markdown"},
                        {"uri": "asusius://telemetry/summary", "name": "telemetry-summary", "mimeType": "application/json"},
                    ]
                }),
            ),
            "resources/templates/list" => Self::ok(id, json!({"resourceTemplates": []})),
            "resources/read" => self.handle_resource_read(id, &params),
            "prompts/list" => Self::ok(
                id,
                json!({
                    "prompts": [
                        {"name": "diagnose-thermals", "title": "Diagnose thermals"},
                        {"name": "optimise-battery", "title": "Optimise battery"}
                    ]
                }),
            ),
            "prompts/get" => self.handle_prompt_get(id, &params),
            _ => Self::err(
                id,
                JSONRPC_METHOD_NOT_FOUND,
                format!("Method not found: {method}"),
            ),
        }
    }

    fn handle_initialize(&mut self, id: Value, params: &Value) -> Value {
        let req_proto = params
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .unwrap_or(MCP_LATEST_PROTOCOL);
        self.protocol = if MCP_SUPPORTED_PROTOCOLS.contains(&req_proto) {
            req_proto.to_string()
        } else {
            MCP_LATEST_PROTOCOL.to_string()
        };
        if let Some(name) = params
            .get("clientInfo")
            .and_then(|c| c.get("name"))
            .and_then(|n| n.as_str())
        {
            self.client_name = clean(name, 80);
        }
        self.init_done = true;
        Self::ok(
            id,
            json!({
                "protocolVersion": self.protocol,
                "capabilities": {
                    "tools": {"listChanged": false},
                    "resources": {"subscribe": false, "listChanged": false},
                    "prompts": {"listChanged": false}
                },
                "serverInfo": {"name": MCP_SERVER_NAME, "version": SERVER_VERSION},
                "instructions": "Asusius exposes an ASUS laptop's profile, charge limit, keyboard, fans, GPU mode, and telemetry. Read-only by default; writes default to dry_run: true."
            }),
        )
    }

    fn handle_resource_read(&mut self, id: Value, params: &Value) -> Value {
        let uri = params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
        let acc = AgentAccess::load_or_default(&self.access_path);
        if !acc.allows(ToolTier::Read, Self::now_s()) {
            return Self::err(id, JSONRPC_INVALID_REQUEST, "Agent read access is disabled");
        }
        match uri {
            "asusius://docs/safety" => Self::ok(
                id,
                json!({"contents": [{"uri": uri, "mimeType": "text/markdown", "text": SAFETY_DOC}]}),
            ),
            "asusius://status" => {
                let data = self.tool_status();
                Self::ok(
                    id,
                    json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": data.to_string()}]}),
                )
            }
            "asusius://capabilities" => {
                let data = self.tool_capabilities();
                Self::ok(
                    id,
                    json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": data.to_string()}]}),
                )
            }
            "asusius://telemetry/summary" => {
                let data = self.tool_telemetry();
                Self::ok(
                    id,
                    json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": data.to_string()}]}),
                )
            }
            _ => Self::err(
                id,
                JSONRPC_RESOURCE_NOT_FOUND,
                format!("Unknown resource: {uri}"),
            ),
        }
    }

    fn handle_prompt_get(&self, id: Value, params: &Value) -> Value {
        let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
        match name {
            "diagnose-thermals" => Self::ok(
                id,
                json!({
                    "description": "Diagnose laptop thermals",
                    "messages": [{"role": "user", "content": {"type": "text", "text": "Inspect telemetry, fan curves, and top processes using dry_run: true for any suggestion."}}]
                }),
            ),
            "optimise-battery" => Self::ok(
                id,
                json!({
                    "description": "Optimise battery life",
                    "messages": [{"role": "user", "content": {"type": "text", "text": "Check battery health, dGPU culprits, and power analytics; propose changes with dry_run: true."}}]
                }),
            ),
            _ => Self::err(
                id,
                JSONRPC_INVALID_PARAMS,
                format!("Unknown prompt: {name}"),
            ),
        }
    }

    fn handle_tool_call(&mut self, id: Value, params: &Value) -> Value {
        let Some(name) = params.get("name").and_then(|v| v.as_str()) else {
            return Self::err(id, JSONRPC_INVALID_PARAMS, "tools/call needs a tool name");
        };
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let args_bytes = serde_json::to_vec(&args)
            .map(|v| v.len())
            .unwrap_or(usize::MAX);
        if args_bytes > MAX_ARGS_BYTES {
            return Self::err(id, JSONRPC_INVALID_PARAMS, "arguments exceed 8 KiB cap");
        }
        let Some(spec) = self.tools.get(name).cloned() else {
            return Self::err(
                id,
                JSONRPC_INVALID_PARAMS,
                format!("Unknown tool: {}", clean(name, 64)),
            );
        };

        let now = Self::now_s();
        let acc = AgentAccess::load_or_default(&self.access_path);
        if !acc.allows(spec.tier, now) {
            let msg = json!({"error": "denied", "reason": format!("access level '{}' does not allow '{}'", acc.effective_level(now).as_str(), name)});
            self.append_audit(name, "denied", &args, &msg);
            return Self::ok(id, Self::tool_result(msg, true));
        }
        if let Some(wait) = self.rate_limiter.check(name, spec.rate_per_min, now) {
            let msg = json!({"error": "rate_limited", "retry_after_s": wait});
            self.append_audit(name, "rate_limited", &args, &msg);
            return Self::ok(id, Self::tool_result(msg, true));
        }

        let (payload, is_err, decision) = self.execute_tool(&spec, &args, &acc, now);
        self.append_audit(name, decision, &args, &payload);
        Self::ok(id, Self::tool_result(payload, is_err))
    }

    fn execute_tool(
        &self,
        spec: &ToolSpec,
        args: &Value,
        acc: &AgentAccess,
        now: f64,
    ) -> (Value, bool, &'static str) {
        if spec.writes {
            let dry_run = args
                .get("dry_run")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let plan = match self.validate_write_plan(spec.name, args) {
                Ok(p) => p,
                Err(e) => {
                    return (
                        json!({"error": "validation", "message": e}),
                        true,
                        "rejected",
                    )
                }
            };
            let (exec_ok, exec_reason) = self.tool_execution_capability(spec.name, args);
            if dry_run {
                return (
                    json!({
                        "dry_run": true,
                        "would_apply": plan,
                        "execution_supported": exec_ok,
                        "execution_status": if exec_ok { "available" } else { "unavailable" },
                        "unavailable_reason": exec_reason,
                    }),
                    false,
                    "dry_run",
                );
            }
            if !exec_ok {
                return (
                    json!({
                        "error": "unavailable",
                        "message": exec_reason.unwrap_or_else(|| "operation unavailable on current backend".into()),
                        "would_apply": plan,
                    }),
                    true,
                    "unavailable",
                );
            }
            let used_approval = args.get("approval_id").and_then(|v| v.as_str());
            if let Some(approval_id) = used_approval {
                match self.consume_approval(approval_id, spec.name, &plan, now) {
                    Ok(()) => {}
                    Err(e) => {
                        return (
                            json!({"error": "approval_invalid", "message": e}),
                            true,
                            "denied",
                        )
                    }
                }
            } else if !acc.pre_approved(spec.tier, now) {
                let reason = clean(
                    args.get("reason").and_then(|v| v.as_str()).unwrap_or(""),
                    200,
                );
                match self.queue_approval(spec, &plan, &reason, now) {
                    Ok(rid) => {
                        return (
                            json!({
                                "status": "pending_approval",
                                "approval_id": rid,
                                "summary": plan,
                                "message": "Waiting for owner approval; poll get_approval_status then repeat with approval_id."
                            }),
                            false,
                            "pending",
                        )
                    }
                    Err(e) => {
                        return (json!({"error": "queue_full", "message": e}), true, "denied")
                    }
                }
            }
            return match self.apply_write(spec.name, args) {
                Ok(res) => {
                    if let Some(rid) = used_approval {
                        self.record_approval_outcome(rid, "executed", None);
                    }
                    (res, false, "executed")
                }
                Err(e) => {
                    if let Some(rid) = used_approval {
                        self.record_approval_outcome(rid, "failed", Some(&e));
                    }
                    (json!({"error": "backend", "message": e}), true, "failed")
                }
            };
        }

        match spec.name {
            "get_status" => (self.tool_status(), false, "allowed"),
            "get_capabilities" => (self.tool_capabilities(), false, "allowed"),
            "get_telemetry" => (self.tool_telemetry(), false, "allowed"),
            "list_processes" => (self.tool_processes(args), false, "allowed"),
            "get_fan_curves" => match self.sysfs.get_fan_curves() {
                Ok(curves) => (
                    json!({"curves": curves, "available": true}),
                    false,
                    "allowed",
                ),
                Err(asusius_core::AsusiusError::BackendUnavailable(msg)) => (
                    json!({"curves": [], "available": false, "reason": msg}),
                    false,
                    "allowed",
                ),
                Err(e) => (
                    json!({"error": "backend_error", "message": e.to_string()}),
                    true,
                    "failed",
                ),
            },
            "get_battery_health" => match self.sysfs.get_battery_health() {
                Ok(bh) => (
                    json!({
                        "energy_full_uwh": bh.energy_full_uwh,
                        "energy_full_design_uwh": bh.energy_full_design_uwh,
                        "capacity_unit": bh.capacity_unit.as_str(),
                        "full_capacity": bh.full_value(),
                        "design_capacity": bh.design_value(),
                        "wear_percent": bh.wear_percent().ok(),
                        "health_percent": bh.health_percent().ok(),
                        "cycle_count": bh.cycle_count,
                    }),
                    false,
                    "allowed",
                ),
                Err(e) => (
                    json!({"error": "backend_error", "message": e.to_string()}),
                    true,
                    "failed",
                ),
            },
            "get_automation_rules" => match AppConfig::load(Some(&self.config_path)) {
                Ok(cfg) => (
                    json!({"enabled": cfg.automation.enabled, "rules": cfg.automation.rules}),
                    false,
                    "allowed",
                ),
                Err(e) => (
                    json!({"error": "config_error", "message": e.to_string()}),
                    true,
                    "failed",
                ),
            },
            "get_keyboard_state" => match self.sysfs.get_kbd_brightness() {
                Ok((level, max)) => (
                    json!({"brightness": level, "max_brightness": max}),
                    false,
                    "allowed",
                ),
                Err(e) => (
                    json!({"error": "backend_error", "message": e.to_string()}),
                    true,
                    "failed",
                ),
            },
            "explain_unavailable" => {
                let feat = args.get("feature").and_then(|v| v.as_str()).unwrap_or("");
                (
                    json!({"feature": clean(feat, 64), "capabilities": self.tool_capabilities()}),
                    false,
                    "allowed",
                )
            }
            "get_approval_status" => {
                let rid = args
                    .get("approval_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                (self.lookup_approval(rid, now), false, "allowed")
            }
            "get_updates" => {
                let path = asusius_core::config::cache_dir().join("updates.json");
                let res = fs::read_to_string(path)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .unwrap_or_else(|| json!({"report": null}));
                (res, false, "allowed")
            }
            "get_update_history" => {
                let st_dir = self
                    .approvals_path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(state_dir);
                let path = st_dir.join("updates-history.jsonl");
                let text = fs::read_to_string(path).unwrap_or_default();
                let runs: Vec<Value> = text
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .rev()
                    .take(50)
                    .collect();
                (json!({"runs": runs}), false, "allowed")
            }
            "get_dgpu_culprits" => {
                let rep =
                    if self.sysfs.is_fake() || std::env::var_os("ASUSIUS_FAKE_WORLD").is_some() {
                        detect_dgpu_culprits_with(&self.sysfs, &asusius_sys::nvml::NoopNvml)
                    } else {
                        let prov = NvidiaSmiFallbackProvider::default();
                        detect_dgpu_culprits_with(&self.sysfs, &prov)
                    };
                (
                    serde_json::to_value(rep).unwrap_or_else(|_| json!({})),
                    false,
                    "allowed",
                )
            }
            "get_power_analytics" => {
                let st_dir = self
                    .approvals_path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(state_dir);
                let store = AnalyticsStore::new(st_dir.join("power_analytics.jsonl"));
                let samples = store.read_since(None, 2000).unwrap_or_default();
                let summary = summarize_samples(&samples, None, None);
                (
                    serde_json::to_value(summary).unwrap_or_else(|_| json!({})),
                    false,
                    "allowed",
                )
            }
            "list_scenarios" => match AppConfig::load(Some(&self.config_path)) {
                Ok(cfg) => (json!({"scenarios": cfg.all_scenarios()}), false, "allowed"),
                Err(e) => (
                    json!({"error": "config_error", "message": e.to_string()}),
                    true,
                    "failed",
                ),
            },
            "run_automation_dry_run" => self.tool_automation_dry_run(args),
            _ => (json!({"error": "unsupported"}), true, "unsupported"),
        }
    }

    fn validate_write_plan(&self, tool: &str, args: &Value) -> Result<Value, String> {
        match tool {
            "set_platform_profile" => {
                let raw = args
                    .get("profile")
                    .and_then(|v| v.as_str())
                    .ok_or("missing profile")?;
                let p = Profile::parse(raw).map_err(|e| e.to_string())?;
                Ok(json!({"profile": p.as_str()}))
            }
            "set_charge_limit" => {
                let pct = args
                    .get("percent")
                    .and_then(|v| v.as_i64())
                    .ok_or("missing percent")?;
                asusius_core::validate_charge_limit(pct).map_err(|e| e.to_string())?;
                Ok(json!({"percent": pct}))
            }
            "set_keyboard_brightness" => {
                let level = args
                    .get("level")
                    .and_then(|v| v.as_u64())
                    .ok_or("missing level")?;
                if level > 65535 {
                    return Err("level out of range".into());
                }
                Ok(json!({"level": level}))
            }
            "set_keyboard_effect" => {
                let mode_str = args
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .ok_or("missing mode")?;
                let mode_id = match mode_str {
                    "static" => 0,
                    "breathe" => 1,
                    "cycle" => 2,
                    "rainbow" => 3,
                    "pulse" => 10,
                    _ => return Err(format!("unknown keyboard mode {mode_str:?}")),
                };
                KbdEffect {
                    mode: mode_id,
                    zone: 0,
                    colour1: [142, 42, 68],
                    colour2: [0, 0, 0],
                    speed: 1,
                    direction: 0,
                }
                .validate()
                .map_err(|e| e.to_string())?;
                Ok(json!({"mode": mode_str}))
            }
            "set_power_limit" => {
                let name = args
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or("missing name")?;
                let val = args
                    .get("value")
                    .and_then(|v| v.as_i64())
                    .ok_or("missing value")?;
                let lim = self
                    .sysfs
                    .get_limits()
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|l| l.name == name)
                    .ok_or_else(|| format!("unknown power limit {name}"))?;
                lim.validate(val).map_err(|e| e.to_string())?;
                Ok(json!({"name": name, "value": val}))
            }
            "set_fan_curve" => {
                let pts = args
                    .get("points")
                    .and_then(|v| v.as_array())
                    .ok_or("missing points")?;
                let mut temps = Vec::with_capacity(pts.len());
                let mut pwms = Vec::with_capacity(pts.len());
                for pt in pts {
                    temps.push(
                        pt.get("temp_c")
                            .and_then(|v| v.as_i64())
                            .ok_or("missing temp_c")?,
                    );
                    pwms.push(
                        pt.get("pwm")
                            .and_then(|v| v.as_i64())
                            .ok_or("missing pwm")?,
                    );
                }
                let fan = args
                    .get("fan")
                    .and_then(|v| v.as_str())
                    .ok_or("missing fan")?;
                let curve =
                    FanCurve::from_lists(fan, &temps, &pwms, true).map_err(|e| e.to_string())?;
                curve.validate_for_agent().map_err(|e| e.to_string())?;
                Ok(json!({"fan": fan, "points": pts}))
            }
            "set_gpu_mode" | "restore_defaults" => Ok(args.clone()),
            _ => Err("unsupported write tool".into()),
        }
    }

    fn apply_write(&self, tool: &str, args: &Value) -> Result<Value, String> {
        let st_dir = self
            .approvals_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(state_dir);
        let persist_hw_state = if crate::is_fake_world_env() {
            false
        } else if self.sysfs.is_fake() {
            self.explicit_dirs
                && !crate::paths_refer_to_same_location(&st_dir, &state_dir())
                && !crate::is_host_default_state_dir(&st_dir)
        } else {
            true
        };
        match tool {
            "set_platform_profile" => {
                let raw = args
                    .get("profile")
                    .and_then(|v| v.as_str())
                    .unwrap_or("balanced");
                let p = Profile::parse(raw).map_err(|e| e.to_string())?;
                let backend = crate::set_profile_preferred(&self.sysfs, p)?;
                if persist_hw_state {
                    let _ = update_hardware_state(&st_dir, |st| {
                        st.profile = Some(p);
                    });
                }
                Ok(json!({"ok": true, "profile": p.as_str(), "backend": backend}))
            }
            "set_charge_limit" => {
                let pct = args.get("percent").and_then(|v| v.as_i64()).unwrap_or(80);
                let backend = crate::set_battery_threshold_preferred(&self.sysfs, pct)?;
                if persist_hw_state {
                    if pct < 100 {
                        clear_one_shot_charge_state(&st_dir);
                    }
                    let _ = update_hardware_state(&st_dir, |st| {
                        st.battery_limit = Some(pct);
                    });
                }
                Ok(json!({"ok": true, "percent": pct, "backend": backend}))
            }
            "set_keyboard_brightness" => {
                let level = args.get("level").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
                self.sysfs
                    .set_kbd_brightness(level)
                    .map_err(|e| e.to_string())?;
                if persist_hw_state {
                    let _ = update_hardware_state(&st_dir, |st| {
                        st.kbd_brightness = Some(level);
                    });
                }
                Ok(json!({"ok": true, "level": level, "backend": "sysfs"}))
            }
            "set_power_limit" => {
                let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let val = args.get("value").and_then(|v| v.as_i64()).unwrap_or(0);
                self.sysfs.set_limit(name, val).map_err(|e| e.to_string())?;
                if persist_hw_state && KNOWN_ARMOURY_ATTRS.contains(&name) {
                    let _ = update_hardware_state(&st_dir, |st| {
                        st.armoury_attrs.insert(name.to_string(), val);
                    });
                }
                Ok(json!({"ok": true, "name": name, "value": val, "backend": "sysfs"}))
            }
            _ => Err("requested hardware write requires D-Bus daemon or interactive helper".into()),
        }
    }

    fn load_approvals(&self) -> ApprovalQueueFile {
        fs::read_to_string(&self.approvals_path)
            .ok()
            .and_then(|t| serde_json::from_str::<ApprovalQueueFile>(&t).ok())
            .unwrap_or(ApprovalQueueFile {
                version: 1,
                requests: Vec::new(),
            })
    }

    fn save_approvals(&self, q: &ApprovalQueueFile) -> Result<(), String> {
        write_json_atomic(&self.approvals_path, q, false).map_err(|e| e.to_string())
    }

    fn queue_approval(
        &self,
        spec: &ToolSpec,
        params: &Value,
        reason: &str,
        now: f64,
    ) -> Result<String, String> {
        let _lock = asusius_core::config::acquire_private_lock_blocking(&approvals_lock_path(
            &self.approvals_path,
        ))
        .map_err(|e| format!("approval lock failed: {e}"))?;
        let mut q = self.load_approvals();
        expire_approvals(&mut q, now);
        prune_approval_history(&mut q, 200);
        let pending_count = q.requests.iter().filter(|r| r.status == "pending").count();
        if pending_count >= MAX_PENDING_APPROVALS {
            let _ = self.save_approvals(&q);
            return Err(format!("{MAX_PENDING_APPROVALS} requests already waiting"));
        }
        let ph = params_hash(spec.name, params);
        let id = generate_approval_id();
        let tier_str = match spec.tier {
            ToolTier::Read => "read",
            ToolTier::Basic => "basic",
            ToolTier::High => "high",
        };
        q.requests.push(ApprovalEntry {
            id: id.clone(),
            tool: spec.name.into(),
            tier: tier_str.into(),
            params: params.clone(),
            params_hash: ph,
            summary: format!("{} {}", spec.name, params),
            reason: reason.into(),
            client: self.client_name.clone(),
            session: self.session_id.clone(),
            created_at: now,
            expires_at: now + PENDING_TTL_S,
            status: "pending".into(),
            decided_at: None,
            decided_by: None,
            use_by: None,
            used_at: None,
            execution_status: None,
            execution_detail: None,
        });
        self.save_approvals(&q)?;
        Ok(id)
    }

    fn consume_approval(
        &self,
        rid: &str,
        tool: &str,
        params: &Value,
        now: f64,
    ) -> Result<(), String> {
        let _lock = asusius_core::config::acquire_private_lock_blocking(&approvals_lock_path(
            &self.approvals_path,
        ))
        .map_err(|e| format!("approval lock failed: {e}"))?;
        let mut q = self.load_approvals();
        expire_approvals(&mut q, now);
        let ph = params_hash(tool, params);
        let entry = q
            .requests
            .iter_mut()
            .find(|r| r.id == rid)
            .ok_or_else(|| format!("unknown approval_id {rid}"))?;
        if entry.status != "approved" {
            return Err(format!("approval is {}", entry.status));
        }
        if entry.session != self.session_id || entry.tool != tool || entry.params_hash != ph {
            return Err("approval parameters or session mismatch".into());
        }
        if entry.use_by.is_none_or(|u| !u.is_finite() || now >= u) {
            entry.status = "expired".into();
            let _ = self.save_approvals(&q);
            return Err("approval expired".into());
        }
        entry.status = "used".into();
        entry.used_at = Some(now);
        self.save_approvals(&q)
    }

    fn record_approval_outcome(&self, rid: &str, status: &str, detail: Option<&str>) {
        let Ok(_lock) = asusius_core::config::acquire_private_lock_blocking(&approvals_lock_path(
            &self.approvals_path,
        )) else {
            return;
        };
        let mut q = self.load_approvals();
        if let Some(entry) = q.requests.iter_mut().find(|r| r.id == rid) {
            entry.execution_status = Some(status.into());
            entry.execution_detail = detail.map(|d| clean(d, 200));
            let _ = self.save_approvals(&q);
        }
    }

    fn tool_execution_capability(&self, tool: &str, args: &Value) -> (bool, Option<String>) {
        let caps = self.sysfs.probe();
        let cap_check = |cap: Capability| match caps.get(&cap) {
            Some(c) if c.available => (true, None),
            Some(c) => (false, Some(c.reason.clone())),
            None => (false, Some("capability unavailable".into())),
        };
        match tool {
            "set_platform_profile" => cap_check(Capability::Profile),
            "set_charge_limit" => cap_check(Capability::BatteryThreshold),
            "set_keyboard_brightness" => cap_check(Capability::KbdBrightness),
            "set_power_limit" => {
                let (ok, reason) = cap_check(Capability::PowerLimits);
                if !ok {
                    return (false, reason);
                }
                if let Some(name) = args.get("name").and_then(|v| v.as_str()) {
                    let exists = self
                        .sysfs
                        .get_limits()
                        .map(|ls| ls.iter().any(|l| l.name == name))
                        .unwrap_or(false);
                    if !exists {
                        return (
                            false,
                            Some(format!("power limit '{name}' not exposed on this hardware")),
                        );
                    }
                }
                (true, None)
            }
            "set_keyboard_effect" | "set_fan_curve" | "set_gpu_mode" | "restore_defaults" => (
                false,
                Some(
                    "requires live D-Bus daemon or interactive helper; preview-only in standalone MCP server"
                        .into(),
                ),
            ),
            _ => (true, None),
        }
    }

    fn tool_automation_dry_run(&self, args: &Value) -> (Value, bool, &'static str) {
        let cfg = match AppConfig::load(Some(&self.config_path)) {
            Ok(c) => c,
            Err(e) => {
                return (
                    json!({"error": "config_error", "message": e.to_string()}),
                    true,
                    "failed",
                )
            }
        };
        let mut rules = match parse_rules_from_values(&cfg.automation.rules) {
            Ok(r) => r,
            Err(e) => {
                return (
                    json!({"error": "config_error", "message": e.to_string()}),
                    true,
                    "failed",
                )
            }
        };
        if let Some(rid) = args.get("rule_id").and_then(|v| v.as_str()) {
            rules.retain(|r| r.id == rid);
            if rules.is_empty() {
                return (
                    json!({"error": "invalid_arguments", "message": format!("unknown rule_id '{}'", clean(rid, 64))}),
                    true,
                    "rejected",
                );
            }
        }

        let (bat_pct, _, _) = self.sysfs.read_battery_snapshot();
        let on_ac = match args.get("on_ac") {
            Some(v) => match v.as_bool() {
                Some(b) => Some(b),
                None => {
                    return (
                        json!({"error": "invalid_arguments", "path": "on_ac", "message": "expected boolean"}),
                        true,
                        "rejected",
                    )
                }
            },
            None => self.sysfs.on_ac(),
        };
        let battery = match args.get("battery") {
            Some(v) => match v.as_u64().filter(|&n| n <= 100) {
                Some(b) => Some(b as u8),
                None => {
                    return (
                        json!({"error": "invalid_arguments", "path": "battery", "message": "expected 0..=100"}),
                        true,
                        "rejected",
                    )
                }
            },
            None => bat_pct,
        };
        let profile = match args.get("profile") {
            Some(v) => match v.as_str().and_then(|s| Profile::parse(s).ok()) {
                Some(p) => Some(p.as_str().to_string()),
                None => {
                    return (
                        json!({"error": "invalid_arguments", "path": "profile", "message": "expected quiet|balanced|performance"}),
                        true,
                        "rejected",
                    )
                }
            },
            None => self
                .sysfs
                .get_profile()
                .ok()
                .map(|p| p.as_str().to_string()),
        };
        let local_minutes = match args.get("time") {
            Some(v) => match v.as_str().and_then(|s| parse_hhmm(s, "time").ok()) {
                Some(m) => m,
                None => {
                    return (
                        json!({"error": "invalid_arguments", "path": "time", "message": "expected HH:MM"}),
                        true,
                        "rejected",
                    )
                }
            },
            None => ((Self::now_s() as u64 / 60) % 1440) as u32,
        };
        let weekday = match args.get("weekday") {
            Some(v) => {
                if let Some(idx) = v.as_u64().filter(|&d| d < 7) {
                    idx as usize
                } else if let Some(s) = v.as_str() {
                    let low = s.trim().to_ascii_lowercase();
                    let Some(pos) = DAYS.iter().position(|&d| d == low) else {
                        return (
                            json!({"error": "invalid_arguments", "path": "weekday", "message": "expected mon..sun"}),
                            true,
                            "rejected",
                        );
                    };
                    pos
                } else {
                    return (
                        json!({"error": "invalid_arguments", "path": "weekday", "message": "expected mon..sun or 0..=6"}),
                        true,
                        "rejected",
                    );
                }
            }
            None => (((Self::now_s() as i64).div_euclid(86400) + 3).rem_euclid(7)) as usize,
        };
        let mut apps = BTreeSet::new();
        if let Some(arr) = args.get("apps") {
            let Some(items) = arr.as_array() else {
                return (
                    json!({"error": "invalid_arguments", "path": "apps", "message": "expected array of strings"}),
                    true,
                    "rejected",
                );
            };
            for item in items {
                let Some(name) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return (
                        json!({"error": "invalid_arguments", "path": "apps", "message": "expected non-empty app names"}),
                        true,
                        "rejected",
                    );
                };
                apps.insert(name.to_ascii_lowercase());
            }
        } else {
            let mut walker = ProcessWalker::new();
            for p in walker.walk(self.sysfs.root(), Self::now_s()) {
                if !p.kthread {
                    apps.insert(p.name.to_ascii_lowercase());
                }
            }
        }

        let world = WorldState {
            now_unix_s: Self::now_s() as i64,
            local_minutes,
            weekday,
            on_ac,
            battery,
            apps,
            desktop_ids: BTreeSet::new(),
            profile,
        };
        let eval = evaluate_rules_preview(&rules, &world);
        (
            json!({
                "dry_run": true,
                "enabled": cfg.automation.enabled,
                "rules_count": rules.len(),
                "inputs": {
                    "on_ac": world.on_ac,
                    "battery": world.battery,
                    "profile": world.profile,
                    "local_minutes": world.local_minutes,
                    "weekday": DAYS[world.weekday % 7],
                },
                "matched": eval["matched"],
                "winners": eval["winners"],
                "actions": eval["actions"],
            }),
            false,
            "allowed",
        )
    }

    fn lookup_approval(&self, rid: &str, now: f64) -> Value {
        let mut q = self.load_approvals();
        for r in &mut q.requests {
            if (r.status == "pending" && now >= r.expires_at)
                || (r.status == "approved" && r.use_by.map(|u| now >= u).unwrap_or(false))
            {
                r.status = "expired".into();
            }
            if r.id == rid {
                return serde_json::to_value(r.clone()).unwrap_or_else(|_| json!({}));
            }
        }
        json!({"error": "not_found", "approval_id": clean(rid, 32)})
    }

    fn append_audit(&self, tool: &str, decision: &str, params: &Value, result: &Value) {
        if let Some(parent) = self.audit_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let line = json!({
            "ts": Self::now_s(),
            "client": clean(&self.client_name, 80),
            "tool": tool,
            "decision": decision,
            "params": params,
            "result": result,
        });
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(asusius_core::config::o_nofollow_flag())
            .mode(0o600)
            .open(&self.audit_path)
        {
            let _ = writeln!(f, "{line}");
        }
    }

    fn tool_status(&self) -> Value {
        let acc = AgentAccess::load_or_default(&self.access_path);
        json!({
            "profile": self.sysfs.get_profile().ok().map(|p| p.as_str().to_string()),
            "battery_threshold": self.sysfs.get_battery_threshold().ok(),
            "cpu_temp_c": self.sysfs.read_cpu_temp_c(),
            "fan_rpm": self.sysfs.read_fan_rpms(),
            "access_level": acc.effective_level(Self::now_s()).as_str(),
        })
    }

    fn tool_capabilities(&self) -> Value {
        let caps = self.sysfs.probe();
        let mut map = serde_json::Map::new();
        for (k, v) in caps {
            map.insert(
                k.as_str().into(),
                serde_json::to_value(v).unwrap_or(Value::Null),
            );
        }
        let mut tool_map = serde_json::Map::new();
        for (name, spec) in &self.tools {
            let (exec_ok, reason) = if spec.writes {
                self.tool_execution_capability(name, &json!({}))
            } else {
                (true, None)
            };
            tool_map.insert(
                name.clone(),
                json!({
                    "preview_supported": true,
                    "execution_supported": exec_ok,
                    "status": if exec_ok { "available" } else { "unavailable" },
                    "reason": reason,
                }),
            );
        }
        map.insert("tools".into(), Value::Object(tool_map));
        Value::Object(map)
    }

    fn tool_telemetry(&self) -> Value {
        let (pct, st, w) = self.sysfs.read_battery_snapshot();
        let culprits = if self.sysfs.is_fake() || std::env::var_os("ASUSIUS_FAKE_WORLD").is_some() {
            detect_dgpu_culprits_with(&self.sysfs, &asusius_sys::nvml::NoopNvml)
        } else {
            let prov = NvidiaSmiFallbackProvider::default();
            detect_dgpu_culprits_with(&self.sysfs, &prov)
        };
        json!({
            "cpu_temp_c": self.sysfs.read_cpu_temp_c(),
            "fan_rpm": self.sysfs.read_fan_rpms(),
            "battery_percent": pct,
            "battery_status": st,
            "battery_power_w": w,
            "gpu_runtime": culprits.runtime_status,
            "gpu_power_w": culprits.power_w,
        })
    }

    fn tool_processes(&self, args: &Value) -> Value {
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(10)
            .clamp(1, 50) as usize;
        let sort = args.get("sort").and_then(|v| v.as_str()).unwrap_or("cpu");
        let include_kernel = args
            .get("include_kernel")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let filter = args
            .get("name_filter")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let mut walker = ProcessWalker::new();
        let mut procs = walker.walk(self.sysfs.root(), Self::now_s());
        if !include_kernel {
            procs.retain(|p| !p.kthread);
        }
        if !filter.is_empty() {
            procs.retain(|p| p.name.to_ascii_lowercase().contains(&filter));
        }
        if sort == "memory" {
            procs.sort_by_key(|a| std::cmp::Reverse(a.rss_bytes));
        } else {
            procs.sort_by(|a, b| {
                b.cpu_pct
                    .partial_cmp(&a.cpu_pct)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        let mut untrusted_fields = Vec::new();
        let rows: Vec<Value> = procs
            .into_iter()
            .take(limit)
            .map(|p| {
                let (safe_name, flagged) = untrusted(&p.name, 64);
                if flagged && !untrusted_fields.contains(&"processes[].name".to_string()) {
                    untrusted_fields.push("processes[].name".to_string());
                }
                json!({
                    "pid": p.pid,
                    "name": safe_name,
                    "cpu_pct": p.cpu_pct,
                    "rss_bytes": p.rss_bytes,
                    "app": p.app.map(|a| untrusted(&a, 64).0),
                })
            })
            .collect();
        json!({"processes": rows, "untrusted_fields": untrusted_fields})
    }

    fn tool_result(data: Value, is_error: bool) -> Value {
        let text = serde_json::to_string(&data).unwrap_or_else(|_| "{}".into());
        json!({
            "content": [{"type": "text", "text": text}],
            "structuredContent": data,
            "isError": is_error,
        })
    }

    fn ok(id: Value, result: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "result": result})
    }

    fn err(id: Value, code: i64, message: impl Into<String>) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
    }

    pub fn serve_stdio(&mut self) -> i32 {
        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        let mut stdout = std::io::stdout();
        let mut buf: Vec<u8> = Vec::with_capacity(1024);
        loop {
            buf.clear();
            let mut too_long = false;
            let mut eof = false;
            loop {
                let avail = match reader.fill_buf() {
                    Ok([]) => {
                        eof = true;
                        break;
                    }
                    Ok(b) => b,
                    Err(_) => return 0,
                };
                if let Some(nl) = avail.iter().position(|&b| b == b'\n') {
                    if !too_long {
                        if buf.len() + nl > MCP_MAX_LINE_BYTES {
                            too_long = true;
                        } else {
                            buf.extend_from_slice(&avail[..nl]);
                        }
                    }
                    reader.consume(nl + 1);
                    break;
                }
                let n = avail.len();
                if !too_long {
                    if buf.len() + n > MCP_MAX_LINE_BYTES {
                        too_long = true;
                        buf.clear();
                    } else {
                        buf.extend_from_slice(avail);
                    }
                }
                reader.consume(n);
            }
            if eof && buf.is_empty() && !too_long {
                break;
            }
            if too_long {
                let resp = Self::err(Value::Null, -32700, "request line exceeds max bytes");
                if let Ok(out) = serde_json::to_string(&resp) {
                    if writeln!(stdout, "{out}").is_err() || stdout.flush().is_err() {
                        break;
                    }
                }
                continue;
            }
            let Ok(line) = std::str::from_utf8(&buf) else {
                let resp = Self::err(Value::Null, -32700, "invalid UTF-8 in request line");
                if let Ok(out) = serde_json::to_string(&resp) {
                    if writeln!(stdout, "{out}").is_err() || stdout.flush().is_err() {
                        break;
                    }
                }
                continue;
            };
            if line.trim().is_empty() {
                continue;
            }
            if let Some(resp) = self.handle_line(line) {
                if let Ok(out) = serde_json::to_string(&resp) {
                    if writeln!(stdout, "{out}").is_err() || stdout.flush().is_err() {
                        break;
                    }
                }
            }
        }
        let _ = APPROVED_TTL_S;
        0
    }
}
