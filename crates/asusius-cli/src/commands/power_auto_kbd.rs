// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::fs;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use asusius_core::automation::{slugify_rule_id, AutomationRule, RuleAction, RuleTrigger};
use asusius_core::config::{
    load_hardware_state, runtime_dir, state_dir, update_hardware_state, write_json_atomic,
    AppConfig, ConfigPatch, HardwareState,
};
use asusius_core::ipc::IpcOp;
use asusius_core::models::{
    aura_direction_from_name, aura_speed_from_name, find_aura_mood, firmware_attr_display_title,
    firmware_attr_value_label, KbdEffect, KbdPowerZoneState, PowerLimit, Profile, AURA_MOODS,
};
use asusius_sys::dbus::{asusd_is_running, DbusTransport, ZbusTransport};
use asusius_sys::sysfs::{write_via_helper_async, SysfsBackend};
use clap::{Args, Subcommand};
use serde_json::{json, Map, Value};

use super::send_ipc_sync;

#[derive(Args, Debug)]
pub struct AttrArgs {
    #[command(subcommand)]
    pub sub: AttrSub,
}

#[derive(Subcommand, Debug)]
pub enum AttrSub {
    /// List exposed asus-armoury / asus-nb-wmi firmware attributes
    List,
    /// Show a single firmware attribute and its metadata
    Get { name: String },
    /// Set a writable firmware attribute within firmware bounds
    Set {
        name: String,
        value: i64,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args, Debug)]
pub struct LimitArgs {
    #[command(subcommand)]
    pub sub: LimitSub,
}

#[derive(Subcommand, Debug)]
pub enum LimitSub {
    /// Set a firmware power limit (PL1/PL2/thermal) within bounds
    Set {
        name: String,
        value: i64,
        #[arg(long)]
        clamp: bool,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args, Debug)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub sub: DaemonSub,
}

#[derive(Subcommand, Debug)]
pub enum DaemonSub {
    Start {
        #[arg(long)]
        dry_run: bool,
    },
    Stop {
        #[arg(long)]
        dry_run: bool,
    },
    Restart {
        #[arg(long)]
        dry_run: bool,
    },
    Status,
    Reload,
    Install {
        #[arg(long)]
        dry_run: bool,
    },
    Uninstall {
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args, Debug)]
pub struct AutomationArgs {
    #[command(subcommand)]
    pub sub: AutomationSub,
}

#[derive(Subcommand, Debug)]
pub enum AutomationSub {
    List,
    Add {
        #[arg(long)]
        name: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        when: Option<String>,
        #[arg(long = "do", value_name = "TYPE=VALUE")]
        actions: Vec<String>,
        #[arg(long, default_value_t = 50)]
        priority: i32,
        #[arg(long, default_value_t = 2)]
        debounce: u32,
        #[arg(long)]
        no_restore: bool,
        #[arg(long)]
        disabled: bool,
        #[arg(long)]
        rule_json: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    Remove {
        id: String,
        #[arg(long)]
        dry_run: bool,
    },
    Enable {
        id: String,
        #[arg(long)]
        dry_run: bool,
    },
    Disable {
        id: String,
        #[arg(long)]
        dry_run: bool,
    },
    Test {
        id: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value = "")]
        state: String,
    },
    DryRun {
        id: Option<String>,
        #[arg(long, default_value = "")]
        state: String,
    },
    Log {
        #[arg(long, default_value_t = 25)]
        tail: usize,
    },
    AddPreset {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args, Debug)]
pub struct KbdArgs {
    #[command(subcommand)]
    pub sub: KbdSub,
}

#[derive(Subcommand, Debug)]
pub enum KbdSub {
    Status,
    Brightness {
        level: u32,
        #[arg(long)]
        dry_run: bool,
    },
    Hw {
        mode: String,
        #[arg(long, default_value = "#9e2a47")]
        colour: String,
        #[arg(long, default_value = "medium")]
        speed: String,
        #[arg(long, default_value = "left")]
        direction: String,
        #[arg(long)]
        dry_run: bool,
    },
    Effect {
        name: String,
        #[arg(long = "param", value_name = "K=V")]
        params: Vec<String>,
        #[arg(long)]
        notifications: Option<String>,
        #[arg(long)]
        start: bool,
        #[arg(long)]
        dry_run: bool,
    },
    Mood {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
    Off {
        #[arg(long)]
        dry_run: bool,
    },
    Flash {
        #[arg(long, default_value = "#ffffff")]
        colour: String,
        #[arg(long, default_value_t = 2)]
        flashes: u32,
        #[arg(long)]
        dry_run: bool,
    },
    /// Show or configure keyboard idle timeout and AC/battery brightness
    Idle {
        #[arg(long)]
        enable: bool,
        #[arg(long)]
        disable: bool,
        #[arg(long)]
        ac_timeout: Option<u32>,
        #[arg(long)]
        battery_timeout: Option<u32>,
        #[arg(long)]
        ac_brightness: Option<String>,
        #[arg(long)]
        battery_brightness: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Show or set keyboard lighting power states (boot/awake/sleep/shutdown)
    Power {
        #[arg(long)]
        boot: Option<bool>,
        #[arg(long)]
        awake: Option<bool>,
        #[arg(long)]
        sleep: Option<bool>,
        #[arg(long)]
        shutdown: Option<bool>,
        #[arg(long)]
        dry_run: bool,
    },
}

pub fn run_attr(args: AttrArgs, sysfs: &SysfsBackend, as_json: bool) -> (i32, String) {
    let pending_reboot = sysfs.armoury_pending_reboot();
    match args.sub {
        AttrSub::List => {
            let attrs = match sysfs.get_attributes() {
                Ok(a) => a,
                Err(e) => return (1, format!("error: {e}")),
            };
            let out = if as_json {
                serde_json::to_string_pretty(&json!({
                    "pending_reboot": pending_reboot,
                    "attributes": attrs,
                }))
                .unwrap_or_default()
            } else if attrs.is_empty() {
                "no firmware attributes exposed".into()
            } else {
                let mut lines: Vec<String> = attrs
                    .iter()
                    .map(|a| {
                        let raw_cur = a
                            .current
                            .as_ref()
                            .map(|v| match v {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_else(|| "—".into());
                        let cur_lbl = if raw_cur == "—" {
                            raw_cur.clone()
                        } else {
                            let l = firmware_attr_value_label(&a.name, &raw_cur);
                            if l == raw_cur {
                                raw_cur
                            } else {
                                format!("{raw_cur} ({l})")
                            }
                        };
                        let poss = if a.possible_values.is_empty() {
                            "—".into()
                        } else {
                            a.possible_values.join(";")
                        };
                        let ro = if a.writable { "rw" } else { "ro" };
                        let reb = if a.requires_reboot { " reboot" } else { "" };
                        let src = if a.source.is_empty() {
                            "asus-armoury"
                        } else {
                            a.source.as_str()
                        };
                        format!(
                            "{:<24} {:<18} [{}] ({ro}{reb}, {src})",
                            a.name, cur_lbl, poss
                        )
                    })
                    .collect();
                if pending_reboot == Some(true) {
                    lines.push("pending_reboot: true (restart required to apply changes)".into());
                }
                lines.join("\n")
            };
            (0, out)
        }
        AttrSub::Get { name } => {
            let attrs = match sysfs.get_attributes() {
                Ok(a) => a,
                Err(e) => return (1, format!("error: {e}")),
            };
            let Some(attr) = attrs
                .into_iter()
                .find(|a| a.name.eq_ignore_ascii_case(&name))
            else {
                return (1, format!("error: unknown firmware attribute '{name}'"));
            };
            let out = if as_json {
                serde_json::to_string_pretty(&json!({
                    "pending_reboot": pending_reboot,
                    "attribute": attr,
                }))
                .unwrap_or_default()
            } else {
                let raw_cur = attr
                    .current
                    .as_ref()
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_else(|| "—".into());
                let title = firmware_attr_display_title(&attr.name, &attr.display_name);
                let val_lbl = if raw_cur == "—" {
                    raw_cur.clone()
                } else {
                    firmware_attr_value_label(&attr.name, &raw_cur)
                };
                format!(
                    "{} ({})\n  value: {} ({})\n  type: {}\n  possible_values: {}\n  writable: {}\n  requires_reboot: {}\n  source: {}\n  pending_reboot: {}",
                    title,
                    attr.name,
                    raw_cur,
                    val_lbl,
                    attr.attr_type,
                    if attr.possible_values.is_empty() {
                        "—".into()
                    } else {
                        attr.possible_values.join(";")
                    },
                    attr.writable,
                    attr.requires_reboot,
                    attr.source,
                    pending_reboot.map_or("unknown", |b| if b { "true" } else { "false" })
                )
            };
            (0, out)
        }
        AttrSub::Set {
            name,
            value,
            dry_run,
        } => {
            let norm = name.trim().to_ascii_lowercase();
            let pair = match sysfs.armoury_attr_write_pair(&norm, value) {
                Ok(p) => p,
                Err(e) => return (1, format!("error: {e}")),
            };
            let mut backend = if pair.0.contains("/asus-nb-wmi/") {
                "sysfs (asus-nb-wmi)"
            } else {
                "sysfs"
            };
            if !dry_run {
                match sysfs.set_attribute(&norm, value) {
                    Ok(()) => {}
                    Err(asusius_core::AsusiusError::PrivilegeRequired(_)) if !sysfs.is_fake() => {
                        let res = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|e| e.to_string())
                            .and_then(|rt| {
                                rt.block_on(write_via_helper_async(
                                    std::slice::from_ref(&pair),
                                    None,
                                    true,
                                ))
                                .map_err(|e| e.to_string())
                            });
                        if let Err(e) = res {
                            return (1, format!("error: {e}"));
                        }
                        backend = "sysfs (asusius-helper)";
                    }
                    Err(e) => return (1, format!("error: {e}")),
                }
                if crate::should_persist_hardware_state(sysfs)
                    && asusius_core::config::KNOWN_ARMOURY_ATTRS.contains(&norm.as_str())
                {
                    let _ = update_hardware_state(&state_dir(), |st| {
                        st.armoury_attrs.insert(norm.clone(), value);
                    });
                }
            }
            let requires_reboot = asusius_core::models::firmware_attr_requires_reboot(&norm);
            let pending_after = if dry_run {
                pending_reboot
            } else {
                sysfs.armoury_pending_reboot()
            };
            let payload = json!({
                "ok": true,
                "dry_run": dry_run,
                "name": norm,
                "value": value,
                "backend": backend,
                "path": pair.0,
                "requires_reboot": requires_reboot,
                "pending_reboot": pending_after,
            });
            let out = if as_json {
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            } else {
                let reb_note = if requires_reboot {
                    " (restart required)"
                } else {
                    ""
                };
                format!(
                    "{} {} {value} via {backend}{reb_note}",
                    norm,
                    if dry_run { "would be set to" } else { "set to" }
                )
            };
            (0, out)
        }
    }
}

pub fn run_limit(args: LimitArgs, sysfs: &SysfsBackend, as_json: bool) -> (i32, String) {
    match args.sub {
        LimitSub::Set {
            name,
            value,
            clamp,
            dry_run,
        } => {
            let lims = match sysfs.get_limits() {
                Ok(l) => l,
                Err(e) => return (1, format!("error: {e}")),
            };
            let found = lims
                .into_iter()
                .find(|l| l.name.eq_ignore_ascii_case(&name))
                .unwrap_or(PowerLimit {
                    name: name.clone(),
                    display_name: name.clone(),
                    current: None,
                    default: None,
                    min: None,
                    max: None,
                    increment: 1,
                });
            let target = if clamp {
                found.clamp(value)
            } else {
                found.validate(value)
            };
            let target = match target {
                Ok(v) => v,
                Err(e) => return (1, format!("error: {e}")),
            };
            let mut backend = "sysfs";
            if !dry_run {
                match sysfs.set_limit(&found.name, target) {
                    Ok(()) => {}
                    Err(asusius_core::AsusiusError::PrivilegeRequired(_)) if !sysfs.is_fake() => {
                        let pair = match sysfs.armoury_attr_write_pair(&found.name, target) {
                            Ok(p) => p,
                            Err(e) => return (1, format!("error: {e}")),
                        };
                        let ok = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|e| e.to_string())
                            .and_then(|rt| {
                                rt.block_on(write_via_helper_async(&[pair], None, true))
                                    .map_err(|e| e.to_string())
                            });
                        if let Err(e) = ok {
                            return (1, format!("error: {e}"));
                        }
                        backend = "sysfs (asusius-helper)";
                    }
                    Err(e) => return (1, format!("error: {e}")),
                }
                if crate::should_persist_hardware_state(sysfs)
                    && asusius_core::config::KNOWN_ARMOURY_ATTRS.contains(&found.name.as_str())
                {
                    let _ = update_hardware_state(&state_dir(), |st| {
                        st.armoury_attrs.insert(found.name.clone(), target);
                    });
                }
            }
            let payload = json!({
                "ok": true,
                "dry_run": dry_run,
                "name": found.name,
                "value": target,
                "clamped": clamp && target != value,
                "backend": backend,
            });
            let out = if as_json {
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            } else {
                format!(
                    "{} {} {}{}",
                    found.name,
                    if dry_run { "would be set to" } else { "set to" },
                    target,
                    if clamp && target != value {
                        " (clamped)"
                    } else {
                        ""
                    }
                )
            };
            (0, out)
        }
    }
}

pub fn run_daemon(args: DaemonArgs, sysfs: &SysfsBackend, as_json: bool) -> (i32, String) {
    let run_systemctl = |subargs: &[&str], dry_run: bool| -> (i32, String) {
        if dry_run {
            let p = json!({
                "ok": true,
                "dry_run": true,
                "command": format!("systemctl --user {}", subargs.join(" ")),
            });
            return (
                0,
                if as_json {
                    serde_json::to_string_pretty(&p).unwrap_or_default()
                } else {
                    format!("would run: systemctl --user {}", subargs.join(" "))
                },
            );
        }
        if sysfs.is_fake() {
            let p = json!({
                "ok": true,
                "dry_run": false,
                "simulated": true,
                "command": format!("systemctl --user {}", subargs.join(" ")),
            });
            return (
                0,
                if as_json {
                    serde_json::to_string_pretty(&p).unwrap_or_default()
                } else {
                    format!("asusiusd: {} (fake mode)", subargs.join(" "))
                },
            );
        }
        match Command::new("systemctl")
            .arg("--user")
            .args(subargs)
            .output()
        {
            Ok(out) => {
                let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let ok = out.status.success();
                let msg = if !txt.is_empty() {
                    txt
                } else if !err.is_empty() {
                    err
                } else if ok {
                    format!("asusiusd: {}", subargs.join(" "))
                } else {
                    "systemctl failed".into()
                };
                let code = if ok { 0 } else { 1 };
                let payload = json!({"ok": ok, "message": msg});
                (
                    code,
                    if as_json {
                        serde_json::to_string_pretty(&payload).unwrap_or_default()
                    } else {
                        msg
                    },
                )
            }
            Err(e) => (1, format!("error: systemctl: {e}")),
        }
    };

    match args.sub {
        DaemonSub::Status => {
            let ipc = send_ipc_sync(IpcOp::Status, json!({}));
            let status_file = fs::read_to_string(runtime_dir().join("status.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok());
            let unit_state = if sysfs.is_fake() {
                "inactive (fake)".to_string()
            } else {
                Command::new("systemctl")
                    .args(["--user", "is-active", "asusiusd.service"])
                    .output()
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "unknown".into())
            };
            let (running, detail) = match (&ipc, &status_file) {
                (Ok(v), _) => (
                    v.get("running").and_then(|x| x.as_bool()).unwrap_or(true),
                    v.clone(),
                ),
                (Err(_), Some(v)) => (
                    v.get("running").and_then(|x| x.as_bool()).unwrap_or(false),
                    v.clone(),
                ),
                (Err(_), None) => (
                    unit_state == "active",
                    json!({"running": unit_state == "active", "systemd": unit_state}),
                ),
            };
            let out = if as_json {
                serde_json::to_string_pretty(&json!({
                    "running": running,
                    "systemd": unit_state,
                    "status": detail,
                }))
                .unwrap_or_default()
            } else {
                let pid = detail.get("pid").and_then(|x| x.as_u64()).unwrap_or(0);
                let prof = detail
                    .get("profile")
                    .and_then(|x| x.as_str())
                    .unwrap_or("—");
                let eff = detail
                    .get("effects")
                    .and_then(|e| e.get("effect").or_else(|| e.get("active")))
                    .and_then(|x| x.as_str())
                    .unwrap_or("off");
                format!(
                    "asusiusd: {} (systemd: {unit_state}, pid={pid}, profile={prof}, effect={eff})",
                    if running { "running" } else { "stopped" }
                )
            };
            (0, out)
        }
        DaemonSub::Start { dry_run } => run_systemctl(&["start", "asusiusd.service"], dry_run),
        DaemonSub::Stop { dry_run } => run_systemctl(&["stop", "asusiusd.service"], dry_run),
        DaemonSub::Restart { dry_run } => run_systemctl(&["restart", "asusiusd.service"], dry_run),
        DaemonSub::Install { dry_run } => {
            run_systemctl(&["enable", "--now", "asusiusd.service"], dry_run)
        }
        DaemonSub::Uninstall { dry_run } => {
            run_systemctl(&["disable", "--now", "asusiusd.service"], dry_run)
        }
        DaemonSub::Reload => match send_ipc_sync(IpcOp::Reload, json!({})) {
            Ok(data) => (
                0,
                if as_json {
                    serde_json::to_string_pretty(
                        &json!({"ok": true, "reloaded": true, "data": data}),
                    )
                    .unwrap_or_default()
                } else {
                    "asusiusd reloaded config".into()
                },
            ),
            Err(_) => run_systemctl(&["reload-or-restart", "asusiusd.service"], false),
        },
    }
}

fn parse_trigger_spec(spec: &str) -> Result<Value, String> {
    let s = spec.trim();
    if s.eq_ignore_ascii_case("ac") {
        return Ok(json!({"type": "power", "source": "ac"}));
    }
    if s.eq_ignore_ascii_case("battery") {
        return Ok(json!({"type": "power", "source": "battery"}));
    }
    if let Some(rest) = s.strip_prefix("battery<") {
        let n: u8 = rest
            .trim()
            .parse()
            .map_err(|_| format!("invalid battery<N threshold: {s}"))?;
        return Ok(json!({"type": "battery", "below": n}));
    }
    if let Some(rest) = s.strip_prefix("battery>") {
        let n: u8 = rest
            .trim()
            .parse()
            .map_err(|_| format!("invalid battery>N threshold: {s}"))?;
        return Ok(json!({"type": "battery", "above": n}));
    }
    if let Some(rest) = s.strip_prefix("app=") {
        let names: Vec<String> = rest
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect();
        if names.is_empty() {
            return Err("app= requires at least one process name".into());
        }
        return Ok(json!({"type": "app", "names": names}));
    }
    if let Some(rest) = s.strip_prefix("profile=") {
        let p = Profile::parse(rest.trim()).map_err(|e| e.to_string())?;
        return Ok(json!({"type": "profile", "value": p.as_str()}));
    }
    if let Some(rest) = s.strip_prefix("time=") {
        let (days, span) = if let Some((d, sp)) = rest.split_once('@') {
            (
                d.split(',')
                    .map(|x| x.trim().to_ascii_lowercase())
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>(),
                sp,
            )
        } else {
            (
                ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
                    .iter()
                    .map(|x| (*x).to_string())
                    .collect(),
                rest,
            )
        };
        let (start, end) = span
            .split_once('-')
            .ok_or_else(|| format!("schedule trigger expects HH:MM-HH:MM, got {s}"))?;
        return Ok(
            json!({"type": "schedule", "days": days, "start": start.trim(), "end": end.trim()}),
        );
    }
    Err(format!("unknown --when spec '{spec}'"))
}

fn parse_action_spec(spec: &str) -> Result<Value, String> {
    let (k, v) = spec
        .split_once('=')
        .ok_or_else(|| format!("--do expects TYPE=VALUE, got '{spec}'"))?;
    let key = k.trim();
    let val = v.trim();
    match key {
        "profile" => Ok(
            json!({"type": "profile", "value": Profile::parse(val).map_err(|e| e.to_string())?.as_str()}),
        ),
        "kbd_colour" | "kbd_color" => Ok(json!({"type": "kbd_colour", "colour": val})),
        "kbd_effect" => {
            if let Some((mode, col)) = val.split_once(':') {
                Ok(json!({"type": "kbd_effect", "mode": mode.trim(), "colour": col.trim()}))
            } else {
                Ok(json!({"type": "kbd_effect", "mode": val}))
            }
        }
        "kbd_brightness" => {
            let n: u32 = val.parse().map_err(|_| format!("bad brightness '{val}'"))?;
            Ok(json!({"type": "kbd_brightness", "value": n}))
        }
        "charge_limit" => {
            let n: i64 = val
                .parse()
                .map_err(|_| format!("bad charge_limit '{val}'"))?;
            Ok(json!({"type": "charge_limit", "value": n}))
        }
        "panel_overdrive" => {
            let on = matches!(
                val.to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes"
            );
            Ok(json!({"type": "panel_overdrive", "value": on}))
        }
        "ppd" => Ok(json!({"type": "ppd", "value": val})),
        "effect" => Ok(json!({"type": "effect", "name": val})),
        other => Err(format!("unknown action type '{other}'")),
    }
}

pub fn run_automation(args: AutomationArgs, sysfs: &SysfsBackend, as_json: bool) -> (i32, String) {
    let cfg_p = crate::cli_config_path(sysfs);
    let mut cfg = AppConfig::load(Some(&cfg_p)).unwrap_or_default();
    let save_cfg = |c: &AppConfig, dry: bool| -> Result<(), String> {
        c.validate().map_err(|e| e.to_string())?;
        if !dry {
            write_json_atomic(&cfg_p, c, true).map_err(|e| e.to_string())?;
            if crate::should_persist_hardware_state(sysfs) {
                let _ = send_ipc_sync(IpcOp::Reload, json!({}));
            }
        }
        Ok(())
    };

    match args.sub {
        AutomationSub::List => {
            let rules = &cfg.automation.rules;
            let out = if as_json {
                serde_json::to_string_pretty(
                    &json!({"enabled": cfg.automation.enabled, "rules": rules}),
                )
                .unwrap_or_default()
            } else if rules.is_empty() {
                "no automation rules configured".into()
            } else {
                rules
                    .iter()
                    .enumerate()
                    .map(|(i, rv)| {
                        if let Ok(r) = AutomationRule::from_value(rv, i) {
                            let st = if r.enabled { "on " } else { "off" };
                            let acts: Vec<String> =
                                r.actions.iter().map(RuleAction::describe).collect();
                            format!(
                                "[{st}] {:<18} {} | when: {} | do: {}",
                                r.id,
                                r.name,
                                r.trigger.describe(),
                                acts.join(", ")
                            )
                        } else {
                            let id = rv.get("id").and_then(|x| x.as_str()).unwrap_or("?");
                            format!("[err] {id} (invalid rule)")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (0, out)
        }
        AutomationSub::Add {
            name,
            id,
            when,
            actions,
            priority,
            debounce,
            no_restore,
            disabled,
            rule_json,
            dry_run,
        } => {
            let mut raw = if let Some(rj) = rule_json {
                match serde_json::from_str::<Value>(&rj) {
                    Ok(v) => v,
                    Err(e) => return (1, format!("error: --rule-json: {e}")),
                }
            } else {
                let Some(w) = when else {
                    return (
                        1,
                        "error: pass --when and at least one --do (or --rule-json)".into(),
                    );
                };
                if actions.is_empty() {
                    return (1, "error: pass at least one --do TYPE=VALUE".into());
                }
                let trig = match parse_trigger_spec(&w) {
                    Ok(t) => t,
                    Err(e) => return (1, format!("error: {e}")),
                };
                let mut acts = Vec::with_capacity(actions.len());
                for a in &actions {
                    match parse_action_spec(a) {
                        Ok(av) => acts.push(av),
                        Err(e) => return (1, format!("error: {e}")),
                    }
                }
                json!({
                    "id": id.unwrap_or_else(|| slugify_rule_id(&name)),
                    "name": name,
                    "trigger": trig,
                    "actions": acts,
                    "priority": priority,
                    "debounce_s": debounce,
                    "restore": !no_restore,
                    "enabled": !disabled,
                })
            };
            if let Some(obj) = raw.as_object_mut() {
                obj.entry("id")
                    .or_insert_with(|| Value::String(slugify_rule_id(&name)));
                obj.entry("name")
                    .or_insert_with(|| Value::String(name.clone()));
            }
            let rule = match AutomationRule::from_value(&raw, 0) {
                Ok(r) => r,
                Err(e) => return (1, format!("error: {e}")),
            };
            cfg.automation
                .rules
                .retain(|r| r.get("id").and_then(|x| x.as_str()) != Some(rule.id.as_str()));
            cfg.automation.rules.push(rule.to_value());
            if let Err(e) = save_cfg(&cfg, dry_run) {
                return (1, format!("error: {e}"));
            }
            let out = if as_json {
                serde_json::to_string_pretty(
                    &json!({"ok": true, "dry_run": dry_run, "rule": rule.to_value()}),
                )
                .unwrap_or_default()
            } else {
                format!(
                    "{} {}: {}",
                    if dry_run { "would add" } else { "added" },
                    rule.id,
                    rule.summary()
                )
            };
            (0, out)
        }
        AutomationSub::Remove { ref id, dry_run }
        | AutomationSub::Enable { ref id, dry_run }
        | AutomationSub::Disable { ref id, dry_run } => {
            let op = match &args.sub {
                AutomationSub::Remove { .. } => "remove",
                AutomationSub::Enable { .. } => "enable",
                _ => "disable",
            };
            let mut found = false;
            if op == "remove" {
                let before = cfg.automation.rules.len();
                cfg.automation
                    .rules
                    .retain(|r| r.get("id").and_then(|x| x.as_str()) != Some(id.as_str()));
                found = cfg.automation.rules.len() != before;
            } else {
                for r in &mut cfg.automation.rules {
                    if r.get("id").and_then(|x| x.as_str()) == Some(id.as_str()) {
                        if let Some(obj) = r.as_object_mut() {
                            obj.insert("enabled".into(), Value::Bool(op == "enable"));
                            found = true;
                        }
                    }
                }
            }
            if !found {
                return (1, format!("error: no rule with id '{id}'"));
            }
            if let Err(e) = save_cfg(&cfg, dry_run) {
                return (1, format!("error: {e}"));
            }
            let out = if as_json {
                serde_json::to_string_pretty(
                    &json!({"ok": true, "dry_run": dry_run, "id": id, "op": op}),
                )
                .unwrap_or_default()
            } else {
                format!("{op}d {id}{}", if dry_run { " (dry-run)" } else { "" })
            };
            (0, out)
        }
        AutomationSub::Test {
            id,
            dry_run: _,
            state,
        }
        | AutomationSub::DryRun { id, state } => {
            let on_ac_real = sysfs.on_ac().unwrap_or(true);
            let bat_pct_real = sysfs.read_battery_snapshot().0.unwrap_or(100);
            let prof_real = sysfs
                .get_profile()
                .map(|p| p.as_str().to_string())
                .unwrap_or_else(|_| "balanced".into());
            let mut on_ac = on_ac_real;
            let mut battery = bat_pct_real;
            let mut profile = prof_real;
            let mut apps: Vec<String> = Vec::new();
            for item in state.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if let Some((k, v)) = item.split_once('=') {
                    match k.trim() {
                        "ac" => on_ac = matches!(v.trim(), "1" | "true" | "yes" | "on"),
                        "battery" => {
                            if let Ok(n) = v.trim().parse::<u8>() {
                                battery = n;
                            }
                        }
                        "profile" => profile = v.trim().to_string(),
                        "apps" | "app" => apps.push(v.trim().to_ascii_lowercase()),
                        _ => {}
                    }
                }
            }
            let parsed = cfg
                .automation
                .rules
                .iter()
                .enumerate()
                .filter_map(|(i, rv)| AutomationRule::from_value(rv, i).ok())
                .filter(|r| id.as_ref().is_none_or(|want| &r.id == want))
                .collect::<Vec<_>>();
            if id.is_some() && parsed.is_empty() {
                return (
                    1,
                    format!("error: no rule with id '{}'", id.unwrap_or_default()),
                );
            }
            let eval: Vec<Value> = parsed
                .iter()
                .map(|r| {
                    let matched = r.enabled
                        && match &r.trigger {
                            RuleTrigger::Power { source } => (source == "ac") == on_ac,
                            RuleTrigger::Battery { below, above, .. } => {
                                below.is_none_or(|b| battery < b)
                                    && above.is_none_or(|a| battery > a)
                            }
                            RuleTrigger::App { names } => names
                                .iter()
                                .any(|n| apps.iter().any(|a| a == &n.to_ascii_lowercase())),
                            RuleTrigger::Profile { value } => value == &profile,
                            RuleTrigger::Schedule { .. } => true,
                        };
                    json!({
                        "id": r.id,
                        "name": r.name,
                        "enabled": r.enabled,
                        "matched": matched,
                        "summary": r.summary(),
                    })
                })
                .collect();
            let out = if as_json {
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "inputs": {"on_ac": on_ac, "battery": battery, "profile": profile, "apps": apps},
                    "results": eval,
                }))
                .unwrap_or_default()
            } else {
                let mut lines = vec![format!(
                    "inputs: ac={on_ac} battery={battery}% profile={profile}"
                )];
                for r in &eval {
                    let m = if r["matched"].as_bool() == Some(true) {
                        "MATCHES"
                    } else {
                        "idle   "
                    };
                    lines.push(format!(
                        "{m} {}: {}",
                        r["id"].as_str().unwrap_or("?"),
                        r["summary"].as_str().unwrap_or("")
                    ));
                }
                lines.join("\n")
            };
            (0, out)
        }
        AutomationSub::Log { tail } => {
            let log_p = crate::scenario_state_dir(sysfs).join("daemon.log");
            let content = fs::read_to_string(&log_p).unwrap_or_default();
            let all: Vec<&str> = content.lines().collect();
            let start = all.len().saturating_sub(tail);
            let slice: Vec<&str> = all[start..].to_vec();
            let out = if as_json {
                serde_json::to_string_pretty(&json!({"entries": slice})).unwrap_or_default()
            } else if slice.is_empty() {
                "automation log is empty".into()
            } else {
                slice.join("\n")
            };
            (0, out)
        }
        AutomationSub::AddPreset { name, dry_run } => {
            let rule_val = match name.as_str() {
                "silent-battery" => json!({
                    "id": "silent-battery",
                    "name": "Silent on Battery",
                    "enabled": true,
                    "trigger": {"type": "power", "source": "battery"},
                    "actions": [
                        {"type": "profile", "value": "quiet"},
                        {"type": "kbd_brightness", "value": 1},
                        {"type": "charge_limit", "value": 80}
                    ],
                    "priority": 40,
                    "debounce_s": 2,
                    "restore": true
                }),
                "docked-gaming" => json!({
                    "id": "docked-gaming",
                    "name": "Docked Max on AC",
                    "enabled": true,
                    "trigger": {"type": "power", "source": "ac"},
                    "actions": [
                        {"type": "profile", "value": "performance"},
                        {"type": "kbd_brightness", "value": 3}
                    ],
                    "priority": 50,
                    "debounce_s": 2,
                    "restore": true
                }),
                "night-study" => json!({
                    "id": "night-study",
                    "name": "Night Study Dim",
                    "enabled": true,
                    "trigger": {"type": "schedule", "days": ["mon","tue","wed","thu","fri","sat","sun"], "start": "22:00", "end": "07:00"},
                    "actions": [
                        {"type": "profile", "value": "quiet"},
                        {"type": "kbd_brightness", "value": 1}
                    ],
                    "priority": 30,
                    "debounce_s": 5,
                    "restore": true
                }),
                _ => return (
                    1,
                    "error: unknown preset (available: silent-battery, docked-gaming, night-study)"
                        .into(),
                ),
            };
            cfg.automation
                .rules
                .retain(|r| r.get("id").and_then(|x| x.as_str()) != Some(name.as_str()));
            cfg.automation.rules.push(rule_val.clone());
            if let Err(e) = save_cfg(&cfg, dry_run) {
                return (1, format!("error: {e}"));
            }
            let out = if as_json {
                serde_json::to_string_pretty(
                    &json!({"ok": true, "dry_run": dry_run, "preset": rule_val}),
                )
                .unwrap_or_default()
            } else {
                format!(
                    "{} preset '{name}'",
                    if dry_run { "would add" } else { "added" }
                )
            };
            (0, out)
        }
    }
}

pub fn run_kbd(args: KbdArgs, sysfs: &SysfsBackend, as_json: bool) -> (i32, String) {
    let cfg_p = crate::cli_config_path(sysfs);
    let mut cfg = AppConfig::load(Some(&cfg_p)).unwrap_or_default();
    match args.sub {
        KbdSub::Status => {
            let bright = sysfs.get_kbd_brightness().ok();
            let saved = if crate::should_persist_hardware_state(sysfs) {
                load_hardware_state(&state_dir())
            } else {
                HardwareState::default()
            };
            let has_hid_aura = sysfs.has_hid_aura();
            let out = json!({
                "brightness": bright.map(|b| b.0),
                "max_brightness": bright.map(|b| b.1),
                "software_effect": cfg.effects.active,
                "notifications_flash": cfg.effects.notifications.enabled,
                "idle": cfg.kbd_idle,
                "power_state": saved.kbd_rgb_state,
                "hidraw_aura": has_hid_aura,
            });
            let text = if as_json {
                serde_json::to_string_pretty(&out).unwrap_or_default()
            } else {
                let btxt = bright
                    .map(|(v, m)| format!("{v}/{m}"))
                    .unwrap_or_else(|| "—".into());
                let idle_bri =
                    |v: Option<u32>| v.map_or_else(|| "unchanged".into(), |n| n.to_string());
                format!(
                    "brightness: {btxt}\nsoftware_effect: {}\nnotifications_flash: {}\nidle: {} (ac={}s, battery={}s, ac_brightness={}, battery_brightness={})\npower_state: {}\nhidraw_aura: {}",
                    cfg.effects.active.as_deref().unwrap_or("off"),
                    if cfg.effects.notifications.enabled {
                        "on"
                    } else {
                        "off"
                    },
                    if cfg.kbd_idle.enabled { "on" } else { "off" },
                    cfg.kbd_idle.ac_timeout_s,
                    cfg.kbd_idle.battery_timeout_s,
                    idle_bri(cfg.kbd_idle.ac_brightness),
                    idle_bri(cfg.kbd_idle.battery_brightness),
                    saved.kbd_rgb_state.as_deref().unwrap_or("—"),
                    if has_hid_aura { "present" } else { "absent" }
                )
            };
            (0, text)
        }
        KbdSub::Brightness { level, dry_run } => {
            let max_bri = sysfs.get_kbd_brightness().map(|(_, m)| m).unwrap_or(3);
            if level > max_bri {
                return (
                    1,
                    format!("error: keyboard brightness must be 0..={max_bri}"),
                );
            }
            let mut backend = "sysfs";
            if !dry_run {
                match sysfs.set_kbd_brightness(level) {
                    Ok(()) => {}
                    Err(asusius_core::AsusiusError::BackendUnavailable(_))
                        if sysfs.is_hid_aura_writable() =>
                    {
                        if let Err(e) = sysfs.set_kbd_brightness_hid(level) {
                            return (1, format!("error: {e}"));
                        }
                        backend = "hidraw (aura)";
                    }
                    Err(asusius_core::AsusiusError::PrivilegeRequired(_)) if !sysfs.is_fake() => {
                        let pair = match sysfs.kbd_brightness_write_pair(level) {
                            Ok(p) => p,
                            Err(e) => return (1, format!("error: {e}")),
                        };
                        let ok = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|e| e.to_string())
                            .and_then(|rt| {
                                rt.block_on(write_via_helper_async(&[pair], None, true))
                                    .map_err(|e| e.to_string())
                            });
                        if let Err(e) = ok {
                            return (1, format!("error: {e}"));
                        }
                        backend = "sysfs (asusius-helper)";
                    }
                    Err(e) => return (1, format!("error: {e}")),
                }
                if crate::should_persist_hardware_state(sysfs) {
                    let _ = update_hardware_state(&state_dir(), |st| {
                        st.kbd_brightness = Some(level);
                    });
                }
            }
            let payload =
                json!({"ok": true, "dry_run": dry_run, "brightness": level, "backend": backend});
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                } else {
                    format!(
                        "keyboard brightness {} {level}",
                        if dry_run { "would be set to" } else { "set to" }
                    )
                },
            )
        }
        KbdSub::Hw {
            mode,
            colour,
            speed,
            direction,
            dry_run,
        } => {
            let mode_id = match mode.to_ascii_lowercase().as_str() {
                "static" => 0,
                "breathe" | "breathing" => 1,
                "cycle" | "color-cycle" => 2,
                "rainbow" => 3,
                "pulse" => 10,
                other => {
                    if let Ok(n) = other.parse::<u32>() {
                        n
                    } else {
                        return (1, format!("error: unknown hardware aura mode '{mode}'"));
                    }
                }
            };
            let hex = colour.trim_start_matches('#');
            if hex.len() != 6 || u32::from_str_radix(hex, 16).is_err() {
                return (1, format!("error: expected #RRGGBB colour, got '{colour}'"));
            }
            let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(158);
            let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(42);
            let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(71);
            let eff = KbdEffect {
                mode: mode_id,
                zone: 0,
                colour1: [r, g, b],
                colour2: [0, 0, 0],
                speed: aura_speed_from_name(&speed),
                direction: aura_direction_from_name(&direction),
            };
            if let Err(e) = eff.validate() {
                return (1, format!("error: {e}"));
            }
            let mut backend = "sysfs";
            let mut cleared_effect: Option<String> = None;
            if !dry_run {
                let persist_state = crate::should_persist_hardware_state(sysfs);
                // Pause/clear any active daemon software effect so it won't overwrite manual RGB.
                if persist_state {
                    if let Ok(mut cfg) = AppConfig::load(Some(&cfg_p)) {
                        if let Some(prev_eff) = cfg
                            .effects
                            .active
                            .take()
                            .filter(|s| !s.is_empty() && s != "off")
                        {
                            let patch = ConfigPatch::SetEffects {
                                value: cfg.effects,
                                expected: None,
                            };
                            if AppConfig::apply_patch(Some(&cfg_p), &patch).is_ok() {
                                if send_ipc_sync(IpcOp::Reload, json!({})).is_ok() {
                                    // Wait briefly for asusiusd to restore prior hardware state before
                                    // writing the new effect so restore_saved cannot race and overwrite it.
                                    for _ in 0..10 {
                                        match send_ipc_sync(IpcOp::Status, json!({})) {
                                            Ok(st)
                                                if st
                                                    .pointer("/effects/running")
                                                    .and_then(|v| v.as_bool())
                                                    == Some(false) =>
                                            {
                                                break;
                                            }
                                            Err(_) => break,
                                            _ => std::thread::sleep(Duration::from_millis(25)),
                                        }
                                    }
                                }
                                cleared_effect = Some(prev_eff);
                            }
                        }
                    }
                }
                if sysfs.is_fake() {
                    if sysfs.has_kbd_rgb_sysfs() {
                        if let Err(e) = sysfs.set_kbd_effect_sysfs(&eff, true) {
                            return (1, format!("error: {e}"));
                        }
                        if persist_state {
                            if let Ok(mode_str) = eff.to_tuf_rgb_mode(true) {
                                let _ = update_hardware_state(&state_dir(), |st| {
                                    st.kbd_rgb_mode = Some(mode_str);
                                });
                            }
                        }
                    } else if sysfs.has_hid_aura() {
                        if let Err(e) = sysfs.set_kbd_effect_hid(&eff, true) {
                            return (1, format!("error: {e}"));
                        }
                        backend = "hidraw (aura)";
                    }
                } else if sysfs.is_kbd_rgb_mode_writable() && eff.to_tuf_rgb_mode(true).is_ok() {
                    let mode_str = match eff.to_tuf_rgb_mode(true) {
                        Ok(s) => s,
                        Err(e) => return (1, format!("error: {e}")),
                    };
                    if let Err(e) = sysfs.set_kbd_effect_sysfs(&eff, true) {
                        return (1, format!("error: {e}"));
                    }
                    if persist_state {
                        let _ = update_hardware_state(&state_dir(), |st| {
                            st.kbd_rgb_mode = Some(mode_str);
                        });
                    }
                    backend = "sysfs";
                } else {
                    let mode_str_opt = eff.to_tuf_rgb_mode(true).ok();
                    let used_asusd = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok()
                        .and_then(|rt| {
                            rt.block_on(async {
                                let tr = tokio::time::timeout(
                                    Duration::from_millis(900),
                                    ZbusTransport::system(),
                                )
                                .await
                                .ok()?
                                .ok()?;
                                if !asusd_is_running(&tr).await {
                                    return None;
                                }
                                Some(tr.set_kbd_effect(&eff).await)
                            })
                        });
                    match used_asusd {
                        Some(Ok(())) => {
                            if persist_state {
                                if let Some(mode_str) = mode_str_opt {
                                    let _ = update_hardware_state(&state_dir(), |st| {
                                        st.kbd_rgb_mode = Some(mode_str);
                                    });
                                }
                            }
                            backend = "asusd (optional)";
                        }
                        Some(Err(e)) if !sysfs.has_kbd_rgb_sysfs() => {
                            return (1, format!("error: {e}"));
                        }
                        _ if sysfs.has_kbd_rgb_sysfs() => {
                            let mode_str = match mode_str_opt {
                                Some(s) => s,
                                None => match eff.to_tuf_rgb_mode(true) {
                                    Ok(s) => s,
                                    Err(e) => return (1, format!("error: {e}")),
                                },
                            };
                            let pair = match sysfs.kbd_rgb_mode_write_pair(&mode_str) {
                                Ok(p) => p,
                                Err(e) => return (1, format!("error: {e}")),
                            };
                            let res = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(|e| e.to_string())
                                .and_then(|rt| {
                                    rt.block_on(write_via_helper_async(&[pair], None, true))
                                        .map_err(|e| e.to_string())
                                });
                            if let Err(e) = res {
                                return (1, format!("error: {e}"));
                            }
                            if persist_state {
                                let _ = update_hardware_state(&state_dir(), |st| {
                                    st.kbd_rgb_mode = Some(mode_str);
                                });
                            }
                            backend = "sysfs (asusius-helper)";
                        }
                        _ if sysfs.is_hid_aura_writable() => {
                            if let Err(e) = sysfs.set_kbd_effect_hid(&eff, true) {
                                return (1, format!("error: {e}"));
                            }
                            backend = "hidraw (aura)";
                        }
                        _ if sysfs.has_hid_aura() => {
                            return (
                                1,
                                "error: ASUS USB HID Aura device is not writable (install 99-asusius.rules and join group asusius)".into(),
                            );
                        }
                        _ => {
                            return (
                                1,
                                "error: kbd_rgb_mode sysfs not present and optional asusd is not running".into(),
                            );
                        }
                    }
                }
            }
            let payload = json!({
                "ok": true,
                "dry_run": dry_run,
                "backend": backend,
                "cleared_effect": cleared_effect,
                "effect": eff,
            });
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                } else {
                    format!(
                        "hardware aura {} mode={mode} colour=#{hex}",
                        if dry_run { "would apply" } else { "applied" }
                    )
                },
            )
        }
        KbdSub::Effect {
            name,
            params,
            notifications,
            start,
            dry_run,
        } => {
            let lower = name.to_ascii_lowercase();
            let known = ["temperature", "audio", "ambient", "profile", "accent"];
            if lower == "list" {
                let rows: Vec<Value> = known.iter().map(|n| json!({"name": n})).collect();
                let out = if as_json {
                    serde_json::to_string_pretty(&rows).unwrap_or_default()
                } else {
                    "temperature\naudio\nambient\nprofile\naccent\noff".into()
                };
                return (0, out);
            }
            let target = if lower == "off" || lower == "none" {
                None
            } else if known.contains(&lower.as_str()) {
                Some(lower)
            } else {
                return (
                    1,
                    format!(
                        "error: unknown effect '{name}' (one of {}, off, list)",
                        known.join(", ")
                    ),
                );
            };
            cfg.effects.active = target.clone();
            if let Some(ref ef_name) = target {
                if !params.is_empty() {
                    let mut obj = cfg
                        .effects
                        .params
                        .get(ef_name)
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_else(Map::new);
                    for kv in &params {
                        if let Some((k, v)) = kv.split_once('=') {
                            let val = if let Ok(i) = v.parse::<i64>() {
                                json!(i)
                            } else if let Ok(f) = v.parse::<f64>() {
                                json!(f)
                            } else if v == "true" || v == "false" {
                                json!(v == "true")
                            } else {
                                json!(v)
                            };
                            obj.insert(k.trim().to_string(), val);
                        }
                    }
                    cfg.effects
                        .params
                        .insert(ef_name.clone(), Value::Object(obj));
                }
            }
            if let Some(ref notif) = notifications {
                cfg.effects.notifications.enabled = notif.eq_ignore_ascii_case("on");
            }
            if !dry_run {
                if let Err(e) = write_json_atomic(&cfg_p, &cfg, true) {
                    return (1, format!("error: {e}"));
                }
                if crate::should_persist_hardware_state(sysfs) {
                    let _ = send_ipc_sync(IpcOp::Reload, json!({}));
                    if start {
                        let _ = Command::new("systemctl")
                            .args(["--user", "start", "asusiusd.service"])
                            .output();
                    }
                }
            }
            let payload = json!({
                "ok": true,
                "dry_run": dry_run,
                "effects": cfg.effects,
                "at": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            });
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                } else {
                    format!(
                        "effect {} {}",
                        if dry_run { "would set" } else { "set to" },
                        target.as_deref().unwrap_or("off")
                    )
                },
            )
        }
        KbdSub::Mood { name, dry_run } => {
            if name == "list" {
                let rows: Vec<Value> = AURA_MOODS
                    .iter()
                    .map(|m| {
                        json!({
                            "id": m.id,
                            "title": m.title,
                            "subtitle": m.subtitle,
                            "effect": m.effect,
                            "colour": m.colour,
                            "brightness": m.brightness,
                        })
                    })
                    .collect();
                let out = if as_json {
                    serde_json::to_string_pretty(&rows).unwrap_or_default()
                } else {
                    AURA_MOODS
                        .iter()
                        .map(|m| {
                            format!(
                                "{:<18} {} ({}, brightness={})",
                                m.id, m.title, m.colour, m.brightness
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                return (0, out);
            }
            let Some(m) = find_aura_mood(&name) else {
                return (
                    1,
                    format!("error: unknown mood '{name}' (use `asusius kbd mood list`)"),
                );
            };
            cfg.effects.active = m.effect.map(ToString::to_string);
            if let Some(eff_name) = m.effect {
                if eff_name == "accent" {
                    cfg.effects
                        .params
                        .insert("accent".into(), json!({"colour": m.colour}));
                }
            }
            if !dry_run {
                if let Err(e) = write_json_atomic(&cfg_p, &cfg, true) {
                    return (1, format!("error: {e}"));
                }
                let _ = sysfs.set_kbd_brightness(m.brightness);
                if crate::should_persist_hardware_state(sysfs) {
                    let _ = send_ipc_sync(IpcOp::Reload, json!({}));
                }
            }
            let payload =
                json!({"ok": true, "dry_run": dry_run, "mood": m.id, "brightness": m.brightness});
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                } else {
                    format!(
                        "mood '{}' {} (brightness={})",
                        m.id,
                        if dry_run { "would apply" } else { "applied" },
                        m.brightness
                    )
                },
            )
        }
        KbdSub::Off { dry_run } => {
            cfg.effects.active = None;
            if !dry_run {
                let _ = write_json_atomic(&cfg_p, &cfg, true);
                let _ = sysfs.set_kbd_brightness(0);
                if crate::should_persist_hardware_state(sysfs) {
                    let _ = send_ipc_sync(IpcOp::Reload, json!({}));
                }
            }
            let payload =
                json!({"ok": true, "dry_run": dry_run, "brightness": 0, "effect": Value::Null});
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                } else {
                    format!(
                        "keyboard {} off",
                        if dry_run { "would turn" } else { "turned" }
                    )
                },
            )
        }
        KbdSub::Flash {
            colour,
            flashes,
            dry_run,
        } => {
            cfg.effects.notifications.colour = colour.clone();
            cfg.effects.notifications.flashes = flashes.clamp(1, 5);
            if !dry_run {
                let _ = write_json_atomic(&cfg_p, &cfg, true);
                if crate::should_persist_hardware_state(sysfs) {
                    let _ = send_ipc_sync(IpcOp::Reload, json!({}));
                }
            }
            let payload = json!({"ok": true, "dry_run": dry_run, "colour": colour, "flashes": cfg.effects.notifications.flashes});
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                } else {
                    format!(
                        "notification flash {} ({colour} x{})",
                        if dry_run { "preview" } else { "configured" },
                        cfg.effects.notifications.flashes
                    )
                },
            )
        }
        KbdSub::Idle {
            enable,
            disable,
            ac_timeout,
            battery_timeout,
            ac_brightness,
            battery_brightness,
            dry_run,
        } => {
            if enable && disable {
                return (1, "error: pass only one of --enable or --disable".into());
            }
            let parse_opt_bri = |raw: &str| -> Result<Option<u32>, String> {
                let t = raw.trim().to_ascii_lowercase();
                if t == "none" || t == "unchanged" {
                    return Ok(None);
                }
                let n = t.parse::<u32>().map_err(|_| {
                    format!("invalid brightness '{raw}' (expected none, unchanged, or 0..=3)")
                })?;
                if n > 3 {
                    return Err(format!("brightness {n} must be 0..=3"));
                }
                Ok(Some(n))
            };
            let mut next = cfg.kbd_idle.clone();
            let mut mutated = false;
            if enable {
                next.enabled = true;
                mutated = true;
            } else if disable {
                next.enabled = false;
                mutated = true;
            }
            if let Some(t) = ac_timeout {
                next.ac_timeout_s = t;
                mutated = true;
            }
            if let Some(t) = battery_timeout {
                next.battery_timeout_s = t;
                mutated = true;
            }
            if let Some(ref b) = ac_brightness {
                match parse_opt_bri(b) {
                    Ok(v) => {
                        next.ac_brightness = v;
                        mutated = true;
                    }
                    Err(e) => return (1, format!("error: {e}")),
                }
            }
            if let Some(ref b) = battery_brightness {
                match parse_opt_bri(b) {
                    Ok(v) => {
                        next.battery_brightness = v;
                        mutated = true;
                    }
                    Err(e) => return (1, format!("error: {e}")),
                }
            }
            if !mutated {
                let out = if as_json {
                    serde_json::to_string_pretty(&next).unwrap_or_default()
                } else {
                    let fmt_b =
                        |v: Option<u32>| v.map_or_else(|| "unchanged".into(), |n| n.to_string());
                    format!(
                        "idle: {}\nac_timeout_s: {}\nbattery_timeout_s: {}\nac_brightness: {}\nbattery_brightness: {}",
                        if next.enabled { "on" } else { "off" },
                        next.ac_timeout_s,
                        next.battery_timeout_s,
                        fmt_b(next.ac_brightness),
                        fmt_b(next.battery_brightness),
                    )
                };
                return (0, out);
            }
            let mut check = cfg.clone();
            check.kbd_idle = next.clone();
            if let Err(e) = check.validate() {
                return (1, format!("error: {e}"));
            }
            if !dry_run {
                let patch = ConfigPatch::SetKbdIdle {
                    expected: None,
                    value: next.clone(),
                };
                if let Err(e) = AppConfig::apply_patch(Some(&cfg_p), &patch) {
                    return (1, format!("error: {e}"));
                }
                if crate::should_persist_hardware_state(sysfs) {
                    let _ = send_ipc_sync(IpcOp::Reload, json!({}));
                }
            }
            let payload = json!({
                "ok": true,
                "dry_run": dry_run,
                "kbd_idle": next,
            });
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                } else {
                    format!(
                        "keyboard idle {} (enabled={}, ac={}s, battery={}s)",
                        if dry_run { "would update" } else { "updated" },
                        next.enabled,
                        next.ac_timeout_s,
                        next.battery_timeout_s,
                    )
                },
            )
        }
        KbdSub::Power {
            boot,
            awake,
            sleep,
            shutdown,
            dry_run,
        } => {
            let persist_state = crate::should_persist_hardware_state(sysfs);
            let saved = if persist_state {
                load_hardware_state(&state_dir())
            } else {
                HardwareState::default()
            };
            let prev_toks: Vec<bool> = saved
                .kbd_rgb_state
                .as_deref()
                .map(|s| {
                    s.split(' ')
                        .filter_map(|t| t.parse::<u8>().ok().map(|n| n != 0))
                        .collect()
                })
                .filter(|v: &Vec<bool>| v.len() == 5)
                .unwrap_or_default();
            let base_boot = prev_toks.get(1).copied().unwrap_or(true);
            let base_awake = prev_toks.get(2).copied().unwrap_or(true);
            let base_sleep = prev_toks.get(3).copied().unwrap_or(true);
            let base_shutdown = prev_toks.get(4).copied().unwrap_or(true);

            let any_flag =
                boot.is_some() || awake.is_some() || sleep.is_some() || shutdown.is_some();
            let target = KbdPowerZoneState {
                zone: 0,
                boot: boot.unwrap_or(base_boot),
                awake: awake.unwrap_or(base_awake),
                sleep: sleep.unwrap_or(base_sleep),
                shutdown: shutdown.unwrap_or(base_shutdown),
            };
            let raw_state = target.to_tuf_rgb_state(true);
            if !any_flag {
                let payload = json!({
                    "boot": target.boot,
                    "awake": target.awake,
                    "sleep": target.sleep,
                    "shutdown": target.shutdown,
                    "raw": saved.kbd_rgb_state,
                    "sysfs_present": sysfs.has_kbd_rgb_state_sysfs(),
                    "hidraw_aura": sysfs.has_hid_aura(),
                });
                let out = if as_json {
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                } else {
                    format!(
                        "boot={} awake={} sleep={} shutdown={}",
                        target.boot, target.awake, target.sleep, target.shutdown
                    )
                };
                return (0, out);
            }

            let mut backend = "sysfs";
            if !dry_run {
                if sysfs.is_fake() {
                    if sysfs.has_kbd_rgb_state_sysfs() {
                        if let Err(e) = sysfs.set_kbd_rgb_state_sysfs(&raw_state) {
                            return (1, format!("error: {e}"));
                        }
                    } else if sysfs.has_hid_aura() {
                        if let Err(e) =
                            sysfs.set_kbd_power_states_hid(std::slice::from_ref(&target))
                        {
                            return (1, format!("error: {e}"));
                        }
                        backend = "hidraw (aura)";
                    } else {
                        return (
                            1,
                            "error: kbd_rgb_state sysfs and USB HID Aura not present".into(),
                        );
                    }
                    if persist_state {
                        let _ = update_hardware_state(&state_dir(), |st| {
                            st.kbd_rgb_state = Some(raw_state.clone());
                        });
                    }
                } else if sysfs.is_kbd_rgb_state_writable() {
                    if let Err(e) = sysfs.set_kbd_rgb_state_sysfs(&raw_state) {
                        return (1, format!("error: {e}"));
                    }
                    if persist_state {
                        let _ = update_hardware_state(&state_dir(), |st| {
                            st.kbd_rgb_state = Some(raw_state.clone());
                        });
                    }
                    backend = "sysfs";
                } else {
                    let used_asusd = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok()
                        .and_then(|rt| {
                            rt.block_on(async {
                                let tr = tokio::time::timeout(
                                    Duration::from_millis(900),
                                    ZbusTransport::system(),
                                )
                                .await
                                .ok()?
                                .ok()?;
                                if !asusd_is_running(&tr).await {
                                    return None;
                                }
                                Some(tr.set_kbd_power_states(std::slice::from_ref(&target)).await)
                            })
                        });
                    match used_asusd {
                        Some(Ok(())) => {
                            if persist_state {
                                let _ = update_hardware_state(&state_dir(), |st| {
                                    st.kbd_rgb_state = Some(raw_state.clone());
                                });
                            }
                            backend = "asusd (optional)";
                        }
                        _ if sysfs.has_kbd_rgb_state_sysfs() => {
                            let pair = match sysfs.kbd_rgb_state_write_pair(&raw_state) {
                                Ok(p) => p,
                                Err(e) => return (1, format!("error: {e}")),
                            };
                            let res = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(|e| e.to_string())
                                .and_then(|rt| {
                                    rt.block_on(write_via_helper_async(&[pair], None, true))
                                        .map_err(|e| e.to_string())
                                });
                            if let Err(e) = res {
                                return (1, format!("error: {e}"));
                            }
                            if persist_state {
                                let _ = update_hardware_state(&state_dir(), |st| {
                                    st.kbd_rgb_state = Some(raw_state.clone());
                                });
                            }
                            backend = "sysfs (asusius-helper)";
                        }
                        _ if sysfs.is_hid_aura_writable() => {
                            if let Err(e) =
                                sysfs.set_kbd_power_states_hid(std::slice::from_ref(&target))
                            {
                                return (1, format!("error: {e}"));
                            }
                            if persist_state {
                                let _ = update_hardware_state(&state_dir(), |st| {
                                    st.kbd_rgb_state = Some(raw_state.clone());
                                });
                            }
                            backend = "hidraw (aura)";
                        }
                        _ => {
                            return (
                                1,
                                "error: kbd_rgb_state sysfs not present and optional asusd is not running".into(),
                            );
                        }
                    }
                }
            }
            let payload = json!({
                "ok": true,
                "dry_run": dry_run,
                "backend": backend,
                "raw": raw_state,
                "state": target,
            });
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                } else {
                    format!(
                        "keyboard power states {} via {backend} (boot={} awake={} sleep={} shutdown={})",
                        if dry_run { "would apply" } else { "applied" },
                        target.boot, target.awake, target.sleep, target.shutdown
                    )
                },
            )
        }
    }
}
