// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::time::{SystemTime, UNIX_EPOCH};

use asusius_core::mcp::{
    append_owner_audit, decide_approval, load_approvals_file, recent_audit, revoke_all_and_cancel,
    AccessLevel, AgentAccess,
};
use asusius_sys::services::{
    refusal_reason, FakeServicesBackend, ServiceAction, ServiceScope, ServiceUnit, ServicesBackend,
    SystemdDbusServices,
};
use asusius_sys::sysfs::SysfsBackend;
use clap::{Args, Subcommand};
use serde_json::{json, Value};

use crate::mcp_server::{build_tool_specs, McpServer};

#[derive(Args, Debug)]
pub struct AgentArgs {
    #[command(subcommand)]
    pub sub: AgentSub,
}

#[derive(Subcommand, Debug)]
pub enum AgentSub {
    Status,
    Level,
    Grant {
        level: String,
        #[arg(long = "for", value_name = "DURATION")]
        duration: Option<String>,
        #[arg(long)]
        enable_high_risk: bool,
        #[arg(long)]
        disable_high_risk: bool,
    },
    Revoke,
    RevokeAll,
    Pending,
    Approve {
        id: String,
    },
    Deny {
        id: String,
    },
    Audit {
        #[arg(long, default_value_t = 20)]
        tail: usize,
    },
    Log {
        #[arg(long, default_value_t = 20)]
        tail: usize,
    },
    Schema,
}

#[derive(Args, Debug)]
pub struct ServicesArgs {
    #[arg(long, global = true)]
    pub user: bool,
    #[arg(long, global = true, value_parser = ["system", "user"])]
    pub scope: Option<String>,
    #[command(subcommand)]
    pub sub: Option<ServicesSub>,
}

#[derive(Subcommand, Debug)]
pub enum ServicesSub {
    List {
        #[arg(long, default_value = "")]
        filter: String,
        #[arg(long, default_value = "all")]
        state: String,
        #[arg(long = "type", default_value = "service")]
        unit_type: String,
        #[arg(long, default_value = "name")]
        sort: String,
    },
    Show {
        name: String,
    },
    Start {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
    Stop {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
    Restart {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
    Enable {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
    Disable {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
}

fn now_unix_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn parse_duration_s(raw: &str) -> Result<f64, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("empty duration".into());
    }
    let mut total_s = 0.0_f64;
    let mut num = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num.push(ch);
            continue;
        }
        let n: f64 = num
            .parse()
            .map_err(|_| format!("invalid duration '{raw}' (use e.g. 15m, 1h, 1h30m)"))?;
        num.clear();
        match ch {
            'h' => total_s += n * 3600.0,
            'm' => total_s += n * 60.0,
            's' => total_s += n,
            _ => return Err(format!("invalid duration unit '{ch}' in '{raw}'")),
        }
    }
    if !num.is_empty() {
        let n: f64 = num
            .parse()
            .map_err(|_| format!("invalid duration '{raw}'"))?;
        total_s += n * 60.0;
    }
    if total_s <= 0.0 || total_s > 86_400.0 {
        return Err("standing grant duration must be between 1s and 24h".into());
    }
    Ok(total_s)
}

fn fmt_remaining(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

pub fn run_agent(args: AgentArgs, sysfs: &SysfsBackend, as_json: bool) -> (i32, String) {
    let now = now_unix_s();
    let cfg_d = crate::cli_config_dir(sysfs);
    let st_d = crate::scenario_state_dir(sysfs);
    let acc_p = cfg_d.join("agent.json");
    let app_p = st_d.join("agent-approvals.json");
    let aud_p = st_d.join("agent-audit.log");

    match args.sub {
        AgentSub::Status | AgentSub::Level => {
            let acc = AgentAccess::load_or_default(&acc_p);
            let q = load_approvals_file(&app_p);
            let pending_n = q
                .requests
                .iter()
                .filter(|r| r.status == "pending" && r.expires_at > now)
                .count();
            let eff = acc.effective_level(now);
            let standing = acc.active_standing(now);
            let payload = json!({
                "enabled": acc.enabled && acc.error.is_none(),
                "level": acc.level.as_str(),
                "effective_level": eff.as_str(),
                "high_risk_tools": acc.high_risk_tools,
                "standing_grant": standing.map(|g| json!({
                    "level": g.level.as_str(),
                    "remaining_s": (g.expires_at - now).max(0.0),
                })),
                "pending": pending_n,
                "error": acc.error,
                "files": {
                    "access": acc_p.display().to_string(),
                    "approvals": app_p.display().to_string(),
                    "audit": aud_p.display().to_string(),
                }
            });
            let out = if as_json {
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            } else {
                let st_txt = standing.map_or_else(
                    || "none".into(),
                    |g| {
                        format!(
                            "{} for {}",
                            g.level.as_str(),
                            fmt_remaining(g.expires_at - now)
                        )
                    },
                );
                format!(
                    "AI assistant access: {}\nlevel: {} (effective {})\nstanding grant: {st_txt}\nhigh-risk tools: {}\npending requests: {pending_n}",
                    if acc.enabled && acc.error.is_none() { "on" } else { "OFF" },
                    acc.level.as_str(),
                    eff.as_str(),
                    if acc.high_risk_tools { "enabled" } else { "disabled" }
                )
            };
            (0, out)
        }
        AgentSub::Grant {
            level,
            duration,
            enable_high_risk,
            disable_high_risk,
        } => {
            let lvl = match AccessLevel::parse(&level) {
                Ok(l) => l,
                Err(e) => return (1, format!("error: {e}")),
            };
            let dur_s = match duration.as_deref() {
                Some(d) => match parse_duration_s(d) {
                    Ok(s) => Some(s),
                    Err(e) => return (1, format!("error: {e}")),
                },
                None => None,
            };
            let mut acc = AgentAccess::load_or_default(&acc_p);
            if enable_high_risk && disable_high_risk {
                return (
                    1,
                    "error: cannot pass both --enable-high-risk and --disable-high-risk".into(),
                );
            }
            if enable_high_risk {
                acc.high_risk_tools = true;
            } else if disable_high_risk {
                acc.high_risk_tools = false;
            }
            if let Some(s) = dur_s {
                if let Err(e) = acc.grant_standing(lvl, s, now) {
                    return (1, format!("error: {e}"));
                }
                acc.enabled = acc.effective_level(now) != AccessLevel::None;
            } else {
                acc.enabled = lvl != AccessLevel::None;
                acc.level = lvl;
                if let Some(sg) = acc.standing_grant.as_ref() {
                    if sg.level > lvl || lvl == AccessLevel::None {
                        acc.standing_grant = None;
                    }
                }
            }
            if let Err(e) = acc.save(&acc_p) {
                return (1, format!("error: {e}"));
            }
            let _ = append_owner_audit(
                &aud_p,
                "grant",
                "grant",
                json!({"level": lvl.as_str(), "for_s": dur_s}),
                Value::Null,
                now,
            );
            let payload = json!({
                "enabled": acc.enabled,
                "level": acc.level.as_str(),
                "effective_level": acc.effective_level(now).as_str(),
                "high_risk_tools": acc.high_risk_tools,
            });
            let out = if as_json {
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            } else {
                format!(
                    "level {}, effective {}{}",
                    acc.level.as_str(),
                    acc.effective_level(now).as_str(),
                    dur_s
                        .map(|s| format!("; standing grant for {}", fmt_remaining(s)))
                        .unwrap_or_default()
                )
            };
            (0, out)
        }
        AgentSub::Revoke | AgentSub::RevokeAll => {
            match revoke_all_and_cancel(&acc_p, &app_p, &aud_p, now) {
                Ok(cancelled) => {
                    let payload = json!({"revoked": true, "cancelled_requests": cancelled});
                    (
                        0,
                        if as_json {
                            serde_json::to_string_pretty(&payload).unwrap_or_default()
                        } else {
                            format!(
                                "agent access off; {cancelled} open request{} cancelled",
                                if cancelled == 1 { "" } else { "s" }
                            )
                        },
                    )
                }
                Err(e) => (1, format!("error: {e}")),
            }
        }
        AgentSub::Pending => {
            let q = load_approvals_file(&app_p);
            let items: Vec<_> = q
                .requests
                .into_iter()
                .filter(|r| r.status == "pending" && r.expires_at > now)
                .collect();
            let out = if as_json {
                serde_json::to_string_pretty(&json!({"pending": items})).unwrap_or_default()
            } else if items.is_empty() {
                "no pending requests".into()
            } else {
                items
                    .iter()
                    .map(|e| format!("{}  {}  (from {})", e.id, e.summary, e.client))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (0, out)
        }
        AgentSub::Approve { id } => match decide_approval(&app_p, &id, true, now) {
            Ok(e) => {
                let _ = append_owner_audit(
                    &aud_p,
                    &e.tool,
                    "approve",
                    e.params.clone(),
                    json!({"id": &e.id}),
                    now,
                );
                let out = if as_json {
                    serde_json::to_string_pretty(&e).unwrap_or_default()
                } else {
                    format!("approved {}: {}", e.id, e.summary)
                };
                (0, out)
            }
            Err(e) => (1, format!("error: {e}")),
        },
        AgentSub::Deny { id } => match decide_approval(&app_p, &id, false, now) {
            Ok(e) => {
                let _ = append_owner_audit(
                    &aud_p,
                    &e.tool,
                    "deny",
                    e.params.clone(),
                    json!({"id": &e.id}),
                    now,
                );
                let out = if as_json {
                    serde_json::to_string_pretty(&e).unwrap_or_default()
                } else {
                    format!("denied {}: {}", e.id, e.summary)
                };
                (0, out)
            }
            Err(e) => (1, format!("error: {e}")),
        },
        AgentSub::Audit { tail } | AgentSub::Log { tail } => {
            let rows = recent_audit(&aud_p, tail);
            let out = if as_json {
                serde_json::to_string_pretty(&json!({"entries": rows})).unwrap_or_default()
            } else if rows.is_empty() {
                "audit log is empty".into()
            } else {
                rows.iter()
                    .map(|r| {
                        let ts_disp = r
                            .get("time")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                            .or_else(|| {
                                r.get("ts")
                                    .and_then(|v| v.as_f64())
                                    .map(|t| format!("{t:.0}"))
                            })
                            .unwrap_or_else(|| "-".into());
                        format!(
                            "{} {:<16} {:<10} {}",
                            ts_disp,
                            r.get("client").and_then(|v| v.as_str()).unwrap_or("-"),
                            r.get("decision").and_then(|v| v.as_str()).unwrap_or("-"),
                            r.get("tool").and_then(|v| v.as_str()).unwrap_or("-")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (0, out)
        }
        AgentSub::Schema => {
            let _ = McpServer::new(sysfs.clone());
            let tools: Vec<Value> = build_tool_specs()
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "title": t.title,
                        "description": t.description,
                        "tier": t.tier,
                        "inputSchema": t.schema,
                    })
                })
                .collect();
            (
                0,
                serde_json::to_string_pretty(&json!({"tools": tools})).unwrap_or_default(),
            )
        }
    }
}

pub fn run_services(args: ServicesArgs, sysfs: &SysfsBackend, as_json: bool) -> (i32, String) {
    let scope = if args.user || args.scope.as_deref() == Some("user") {
        ServiceScope::User
    } else {
        ServiceScope::System
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return (1, format!("error: runtime failed: {e}")),
    };
    let fake_be = FakeServicesBackend::default();
    let real_be = SystemdDbusServices::with_sysfs_root(sysfs.root().to_path_buf());
    let be: &dyn ServicesBackend = if sysfs.is_fake() { &fake_be } else { &real_be };

    let units: Vec<ServiceUnit> = match rt.block_on(be.list_units(scope, true)) {
        Ok(u) => u,
        Err(e) => return (1, format!("error: {e}")),
    };

    let sub = args.sub.unwrap_or(ServicesSub::List {
        filter: String::new(),
        state: "all".into(),
        unit_type: "service".into(),
        sort: "name".into(),
    });

    match sub {
        ServicesSub::List {
            filter,
            state,
            unit_type,
            sort,
        } => {
            let f_low = filter.to_ascii_lowercase();
            let mut rows: Vec<ServiceUnit> = units
                .into_iter()
                .filter(|u| {
                    (f_low.is_empty()
                        || u.name.to_ascii_lowercase().contains(&f_low)
                        || u.description.to_ascii_lowercase().contains(&f_low))
                        && (unit_type == "all" || u.unit_type == unit_type)
                        && match state.as_str() {
                            "running" | "active" => u.active_state == "active",
                            "failed" => u.active_state == "failed",
                            "inactive" => u.active_state == "inactive",
                            "enabled" => u.unit_file_state == "enabled",
                            "disabled" => u.unit_file_state == "disabled",
                            _ => true,
                        }
                })
                .collect();
            match sort.as_str() {
                "state" => rows.sort_by(|a, b| {
                    a.active_state
                        .cmp(&b.active_state)
                        .then(a.name.cmp(&b.name))
                }),
                "memory" => rows.sort_by_key(|a| std::cmp::Reverse(a.memory_bytes.unwrap_or(0))),
                "pid" => rows.sort_by_key(|a| std::cmp::Reverse(a.main_pid.unwrap_or(0))),
                _ => rows.sort_by(|a, b| a.name.cmp(&b.name)),
            }
            let out = if as_json {
                serde_json::to_string_pretty(&rows).unwrap_or_default()
            } else {
                rows.iter()
                    .map(|u| {
                        let mem = u.memory_bytes.filter(|&b| b > 0).map_or_else(
                            || "–".into(),
                            |b| format!("{:.1} MiB", b as f64 / 1_048_576.0),
                        );
                        let pid = u.main_pid.map_or_else(String::new, |p| p.to_string());
                        format!(
                            "{:<46} {:<10} {:<10} {:>7} {:>10}  {}",
                            u.name,
                            u.state_text(),
                            u.enabled_text(),
                            pid,
                            mem,
                            u.description
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (0, out)
        }
        ServicesSub::Show { name } => {
            let Some(u) = units.iter().find(|u| u.name == name) else {
                return (1, format!("error: no unit '{name}'"));
            };
            let det = rt.block_on(be.details(u));
            let payload = json!({
                "unit": u,
                "details": det,
                "allowed": {
                    "start": refusal_reason(u, ServiceAction::Start).is_none(),
                    "stop": refusal_reason(u, ServiceAction::Stop).is_none(),
                    "restart": refusal_reason(u, ServiceAction::Restart).is_none(),
                    "enable": refusal_reason(u, ServiceAction::Enable).is_none(),
                    "disable": refusal_reason(u, ServiceAction::Disable).is_none(),
                }
            });
            let out = if as_json {
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            } else {
                format!(
                    "{}\n  state: {} ({})\n  preset/file: {}\n  pid: {}\n  memory: {}\n  description: {}",
                    u.name,
                    u.state_text(),
                    u.active_state,
                    u.enabled_text(),
                    u.main_pid.map_or_else(|| "—".into(), |p| p.to_string()),
                    u.memory_bytes.map_or_else(|| "—".into(), |b| format!("{:.1} MiB", b as f64 / 1_048_576.0)),
                    u.description
                )
            };
            (0, out)
        }
        ServicesSub::Start { ref name, dry_run }
        | ServicesSub::Stop { ref name, dry_run }
        | ServicesSub::Restart { ref name, dry_run }
        | ServicesSub::Enable { ref name, dry_run }
        | ServicesSub::Disable { ref name, dry_run } => {
            let action = match &sub {
                ServicesSub::Start { .. } => ServiceAction::Start,
                ServicesSub::Stop { .. } => ServiceAction::Stop,
                ServicesSub::Restart { .. } => ServiceAction::Restart,
                ServicesSub::Enable { .. } => ServiceAction::Enable,
                ServicesSub::Disable { .. } => ServiceAction::Disable,
                _ => unreachable!(),
            };
            let Some(u) = units.iter().find(|u| &u.name == name) else {
                return (1, format!("error: no unit '{name}'"));
            };
            if let Some(why) = refusal_reason(u, action) {
                return (1, format!("refused: {}: {why}", u.name));
            }
            if dry_run {
                let payload = json!({"ok": true, "dry_run": true, "unit": u.name, "action": action.as_str(), "scope": scope.as_str()});
                return (
                    0,
                    if as_json {
                        serde_json::to_string_pretty(&payload).unwrap_or_default()
                    } else {
                        format!("would {} {} ({})", action.as_str(), u.name, scope.as_str())
                    },
                );
            }
            match rt.block_on(be.act(u, action)) {
                Ok(msg) => (
                    0,
                    if as_json {
                        serde_json::to_string_pretty(&json!({"ok": true, "unit": u.name, "action": action.as_str(), "message": msg})).unwrap_or_default()
                    } else {
                        msg
                    },
                ),
                Err(e) => (1, format!("error: {e}")),
            }
        }
    }
}
