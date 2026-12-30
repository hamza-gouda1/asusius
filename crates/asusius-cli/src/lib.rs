// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

pub mod commands;
pub mod mcp_server;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use asusius_core::analytics::{summarize_samples, AnalyticsStore};
use asusius_core::config::{
    clear_one_shot_charge_state, config_dir, runtime_dir, state_dir, update_hardware_state,
    AppConfig,
};
use asusius_core::ipc::{IpcOp, IpcRequest};
use asusius_core::models::{CapStatus, Capability, Profile};
use asusius_core::quirks::QuirkRegistry;
use asusius_core::sanitize::{redact_hardware_report, RedactContext};
use asusius_sys::culprits::detect_dgpu_culprits_with;
use asusius_sys::dbus::{asusd_is_running, DbusTransport, ZbusTransport};
use asusius_sys::nvml::{DgpuStateMachine, NvidiaSmiFallbackProvider};
use asusius_sys::sysfs::{write_via_helper_async, SysfsBackend};
use clap::{Args, Parser, Subcommand};
use serde_json::{json, Value};

use crate::mcp_server::McpServer;
pub use commands::updates::{UpdatesArgs, UpdatesSub};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn is_fake_world_env() -> bool {
    env::var("ASUSIUS_FAKE_WORLD").ok().is_some_and(|v| {
        let t = v.trim();
        !t.is_empty()
            && !matches!(
                t.to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
    })
}

/// Returns `true` only when hardware mutations target real host hardware
/// (neither a fake sysfs root nor `ASUSIUS_FAKE_WORLD=1`).
pub fn should_persist_hardware_state(sysfs: &SysfsBackend) -> bool {
    !sysfs.is_fake() && !is_fake_world_env()
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::Prefix(p) => out.push(p.as_os_str()),
            std::path::Component::RootDir => out.push(comp.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(c) => out.push(c),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

fn canonicalize_via_ancestors(abs: &Path) -> Option<PathBuf> {
    let mut tail = Vec::new();
    let mut cur = abs;
    loop {
        if let Ok(canon) = fs::canonicalize(cur) {
            let mut res = canon;
            for seg in tail.into_iter().rev() {
                res.push(seg);
            }
            return Some(normalize_lexical(&res));
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => return None,
        }
    }
}

pub(crate) fn resolve_path_canonical(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    if let Some(resolved) = canonicalize_via_ancestors(&abs) {
        return resolved;
    }
    let norm = normalize_lexical(&abs);
    if let Ok(canon) = fs::canonicalize(&norm) {
        return canon;
    }
    canonicalize_via_ancestors(&norm).unwrap_or(norm)
}

pub(crate) fn paths_refer_to_same_location(a: &Path, b: &Path) -> bool {
    resolve_path_canonical(a) == resolve_path_canonical(b)
}

fn default_host_user_dir(rel: &str) -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(rel))
}

pub(crate) fn is_host_default_state_dir(dir: &Path) -> bool {
    default_host_user_dir(".local/state/asusius")
        .is_some_and(|def| paths_refer_to_same_location(dir, &def))
}

pub(crate) fn is_host_default_config_dir(dir: &Path) -> bool {
    default_host_user_dir(".config/asusius")
        .is_some_and(|def| paths_refer_to_same_location(dir, &def))
}

pub(crate) fn fake_isolated_dir(sysfs: &SysfsBackend, subdir: &str) -> PathBuf {
    if sysfs.is_fake() {
        sysfs.root().join(subdir)
    } else {
        env::temp_dir().join(format!("asusius-{subdir}-{}", std::process::id()))
    }
}

pub(crate) fn scenario_state_dir(sysfs: &SysfsBackend) -> PathBuf {
    if should_persist_hardware_state(sysfs) {
        return state_dir();
    }
    if is_fake_world_env() {
        return fake_isolated_dir(sysfs, "fake-state");
    }
    let explicit_state = ["ASUSIUS_STATE_DIR", "XDG_STATE_HOME", "ASUSIUS_FAKE_ROOT"]
        .iter()
        .any(|k| env::var_os(k).is_some_and(|v| !v.is_empty()));
    if explicit_state {
        let candidate = state_dir();
        if !is_host_default_state_dir(&candidate) {
            return candidate;
        }
    }
    fake_isolated_dir(sysfs, "fake-state")
}

pub(crate) fn cli_config_dir(sysfs: &SysfsBackend) -> PathBuf {
    if should_persist_hardware_state(sysfs) {
        return config_dir();
    }
    if is_fake_world_env() {
        return fake_isolated_dir(sysfs, "fake-config");
    }
    let explicit_cfg = ["ASUSIUS_CONFIG_DIR", "XDG_CONFIG_HOME", "ASUSIUS_FAKE_ROOT"]
        .iter()
        .any(|k| env::var_os(k).is_some_and(|v| !v.is_empty()));
    if explicit_cfg {
        let candidate = config_dir();
        if !is_host_default_config_dir(&candidate) {
            return candidate;
        }
    }
    fake_isolated_dir(sysfs, "fake-config")
}

pub(crate) fn cli_config_path(sysfs: &SysfsBackend) -> PathBuf {
    cli_config_dir(sysfs).join("config.json")
}

#[derive(Parser, Debug)]
#[command(name = "asusius", version = VERSION, about = "ASUS TUF/ROG control")]
pub struct Cli {
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Summary of everything readable
    Status,
    /// Temperatures, fans, GPU, battery power
    Telemetry,
    /// Power limits with firmware bounds
    Limits,
    /// What each backend can do and why not
    Capabilities,
    /// Sanitized diagnostic bundle and hardware quirk reports
    Doctor(DoctorArgs),
    /// Sanitized hardware report and active backend summary
    Hardware,
    /// Platform profile (get / set)
    Profile(ProfileArgs),
    /// Battery charge limit
    Battery(BatteryArgs),
    /// Processes keeping the NVIDIA dGPU awake
    Culprits,
    /// Unified Power Scenarios
    Scenarios(ScenarioArgs),
    /// Battery health & power analytics
    Analytics(AnalyticsArgs),
    /// Power limits (write)
    Limit(commands::power_auto_kbd::LimitArgs),
    /// Firmware attributes (asus-armoury / asus-nb-wmi)
    Attr(commands::power_auto_kbd::AttrArgs),
    /// Manage the asusiusd background daemon
    Daemon(commands::power_auto_kbd::DaemonArgs),
    /// Automation rules (trigger -> actions)
    Automation(commands::power_auto_kbd::AutomationArgs),
    /// Keyboard backlight brightness, hardware aura, and software effects
    Kbd(commands::power_auto_kbd::KbdArgs),
    /// Watch live daemon IPC events
    Watch,
    /// Manage AI assistant access, standing grants, and approvals
    Agent(commands::agent_services::AgentArgs),
    /// Inspect and control systemd services
    Services(commands::agent_services::ServicesArgs),
    /// Software, firmware, and driver updates
    Updates(UpdatesArgs),
    /// MCP JSON-RPC 2.0 server over stdio
    Mcp(McpArgs),
}

#[derive(Args, Debug)]
pub struct DoctorArgs {
    #[arg(long)]
    pub hardware_report: bool,
    #[arg(long, default_value = "markdown")]
    pub format: String,
    #[arg(long)]
    pub reset_quirks: bool,
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Args, Debug)]
pub struct ProfileArgs {
    #[command(subcommand)]
    pub sub: ProfileSub,
}

#[derive(Subcommand, Debug)]
pub enum ProfileSub {
    Get,
    Set {
        name: String,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args, Debug)]
pub struct BatteryArgs {
    #[command(subcommand)]
    pub sub: BatterySub,
}

#[derive(Subcommand, Debug)]
pub enum BatterySub {
    Limit {
        percent: i64,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args, Debug)]
pub struct ScenarioArgs {
    #[command(subcommand)]
    pub sub: ScenarioSub,
}

#[derive(Subcommand, Debug)]
pub enum ScenarioSub {
    List,
    Show {
        id: String,
    },
    Apply {
        id: String,
        #[arg(long)]
        dry_run: bool,
    },
    Restore {
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args, Debug)]
pub struct AnalyticsArgs {
    #[arg(long, default_value = "7d")]
    pub since: String,
    #[arg(long, default_value = "text")]
    pub format: String,
}

#[derive(Args, Debug)]
pub struct McpArgs {
    #[arg(long)]
    pub print_config: bool,
}

pub fn run_with_sysfs(cli: Cli, sysfs: SysfsBackend) -> (i32, String) {
    let as_json = cli.json;
    match cli.command {
        Command::Status => {
            let mut map = BTreeMap::new();
            map.insert(
                "profile",
                match sysfs.get_profile() {
                    Ok(p) => json!({"value": p.as_str(), "backend": "sysfs"}),
                    Err(e) => json!({"error": e.to_string()}),
                },
            );
            map.insert(
                "battery_threshold",
                match sysfs.get_battery_threshold() {
                    Ok(v) => json!({"value": v, "backend": "sysfs"}),
                    Err(e) => json!({"error": e.to_string()}),
                },
            );
            map.insert(
                "battery_health",
                match sysfs.get_battery_health() {
                    Ok(bh) => json!({
                        "value": {
                            "energy_full_uwh": bh.energy_full_uwh,
                            "energy_full_design_uwh": bh.energy_full_design_uwh,
                            "capacity_unit": bh.capacity_unit.as_str(),
                            "full_capacity": bh.full_value(),
                            "design_capacity": bh.design_value(),
                            "cycle_count": bh.cycle_count,
                            "wear_percent": bh.wear_percent().ok(),
                            "health_percent": bh.health_percent().ok(),
                        },
                        "backend": "sysfs"
                    }),
                    Err(e) => json!({"error": e.to_string()}),
                },
            );
            map.insert(
                "kbd_brightness",
                match sysfs.get_kbd_brightness() {
                    Ok((v, max)) => json!({"value": {"level": v, "max": max}, "backend": "sysfs"}),
                    Err(e) => json!({"error": e.to_string()}),
                },
            );
            map.insert(
                "power_limits",
                match sysfs.get_limits() {
                    Ok(lims) => json!({"value": lims, "backend": "sysfs"}),
                    Err(e) => json!({"error": e.to_string()}),
                },
            );
            map.insert(
                "fan_curves",
                match sysfs.get_fan_curves() {
                    Ok(c) => json!({"value": c, "backend": "sysfs"}),
                    Err(e) => json!({"error": e.to_string()}),
                },
            );
            let out = if as_json {
                serde_json::to_string_pretty(&map).unwrap_or_default()
            } else {
                map.iter()
                    .map(|(k, v)| {
                        if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                            format!("{k:<18} unavailable ({err})")
                        } else {
                            format!("{k:<18} [sysfs] {}", v.get("value").unwrap_or(&Value::Null))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (0, out)
        }
        Command::Telemetry => {
            let (pct, st, w) = sysfs.read_battery_snapshot();
            let culprits = if sysfs.is_fake() || env::var_os("ASUSIUS_FAKE_WORLD").is_some() {
                detect_dgpu_culprits_with(&sysfs, &asusius_sys::nvml::NoopNvml)
            } else {
                let prov = NvidiaSmiFallbackProvider::default();
                detect_dgpu_culprits_with(&sysfs, &prov)
            };
            let cpu_temp_c = sysfs.read_cpu_temp_c();
            let fan_rpm = sysfs.read_fan_rpms();
            let profile = sysfs.get_profile().ok().map(|p| p.as_str().to_string());
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let mut gpu_temp_c: Option<f64> = None;
            let mut gpu_power_w = culprits.power_w;
            let mut gpu_util_pct: Option<f64> = None;
            if culprits.dgpu_active {
                if let Some(dev) = sysfs
                    .display_devices()
                    .into_iter()
                    .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"))
                {
                    let mut sm = DgpuStateMachine::new_fd_free(!sysfs.is_fake());
                    let out = sm.sample(&dev.dir, &dev.addr, now);
                    if let Some(m) = out.snapshot {
                        gpu_temp_c = m.temp_c;
                        if m.power_w.is_some() {
                            gpu_power_w = m.power_w;
                        }
                        gpu_util_pct = m.util_pct;
                    }
                    sm.shutdown_if_open();
                }
            }
            let data = json!({
                "backend": "sysfs",
                "timestamp": now,
                "profile": profile,
                "on_ac": sysfs.on_ac(),
                "cpu_temp_c": cpu_temp_c,
                "fan_rpm": fan_rpm,
                "battery_percent": pct,
                "battery_status": st,
                "battery_power_w": w,
                "gpu_runtime": culprits.runtime_status,
                "gpu_temp_c": gpu_temp_c,
                "gpu_power_w": gpu_power_w,
                "gpu_util_pct": gpu_util_pct,
            });
            let out = if as_json {
                serde_json::to_string_pretty(&data).unwrap_or_default()
            } else {
                let fans_str = if fan_rpm.is_empty() {
                    "none".into()
                } else {
                    fan_rpm
                        .iter()
                        .map(|(k, v)| format!("{k}={v} RPM"))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                format!(
                    "profile: {}\non_ac: {}\ncpu_temp_c: {}\nfan_rpm: {}\nbattery_percent: {}\nbattery_status: {}\nbattery_power_w: {}\ngpu_runtime: {}\ngpu_temp_c: {}\ngpu_power_w: {}\ngpu_util_pct: {}",
                    profile.as_deref().unwrap_or("—"),
                    sysfs.on_ac().map_or("—", |b| if b { "yes" } else { "no" }),
                    fmt_opt_f64(cpu_temp_c, 1, " °C"),
                    fans_str,
                    pct.map_or_else(|| "—".into(), |p| format!("{p}%")),
                    st.as_deref().unwrap_or("—"),
                    fmt_opt_f64(w, 2, " W"),
                    culprits.runtime_status.as_deref().unwrap_or("—"),
                    fmt_opt_f64(gpu_temp_c, 1, " °C"),
                    fmt_opt_f64(gpu_power_w, 2, " W"),
                    fmt_opt_f64(gpu_util_pct, 0, "%"),
                )
            };
            (0, out)
        }
        Command::Limits => {
            let lims = sysfs.get_limits().unwrap_or_default();
            let out = if as_json {
                serde_json::to_string_pretty(&json!({"backend": "sysfs", "limits": lims}))
                    .unwrap_or_default()
            } else if lims.is_empty() {
                "no power limits".into()
            } else {
                lims.iter()
                    .map(|x| {
                        let rng = match (x.min, x.max) {
                            (Some(lo), Some(hi)) => format!("[{lo}..{hi}]"),
                            _ => "[bounds unknown]".into(),
                        };
                        format!(
                            "{:<20} current={} default={} {rng}",
                            x.name,
                            fmt_opt_i64(x.current),
                            fmt_opt_i64(x.default),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (0, out)
        }
        Command::Capabilities => {
            let (caps, backends) = probe_capabilities_live(&sysfs);
            let out = if as_json {
                let mut m = serde_json::Map::new();
                for (k, v) in caps {
                    let backend_val = backends
                        .get(&k)
                        .map(|s| Value::String(s.clone()))
                        .unwrap_or(Value::Null);
                    m.insert(
                        k.as_str().into(),
                        json!({
                            "available": v.available,
                            "backend": backend_val,
                            "fallbacks": [],
                            "unavailable": if v.available { json!({}) } else { json!({"sysfs": v.reason}) },
                        }),
                    );
                }
                serde_json::to_string_pretty(&Value::Object(m)).unwrap_or_default()
            } else {
                Capability::ALL
                    .iter()
                    .map(|c| {
                        let st = &caps[c];
                        if st.available {
                            let bk = backends.get(c).map(String::as_str).unwrap_or("sysfs");
                            format!("{:<20} {bk}", c.as_str())
                        } else {
                            format!("{:<20} UNAVAILABLE ({})", c.as_str(), st.reason)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (0, out)
        }
        Command::Doctor(dargs) => run_doctor(dargs, &sysfs, as_json),
        Command::Hardware => run_doctor(
            DoctorArgs {
                hardware_report: true,
                format: if as_json { "json" } else { "markdown" }.into(),
                reset_quirks: false,
                dry_run: false,
            },
            &sysfs,
            as_json,
        ),
        Command::Profile(pargs) => match pargs.sub {
            ProfileSub::Get => match sysfs.get_profile() {
                Ok(p) => {
                    let out = if as_json {
                        serde_json::to_string_pretty(
                            &json!({"profile": p.as_str(), "backend": "sysfs"}),
                        )
                        .unwrap_or_default()
                    } else {
                        format!("{} (sysfs)", p.as_str())
                    };
                    (0, out)
                }
                Err(e) => (1, format!("error: {e}")),
            },
            ProfileSub::Set { name, dry_run } => match Profile::parse(&name) {
                Ok(p) => {
                    let mut backend = "sysfs";
                    if !dry_run {
                        match set_profile_preferred(&sysfs, p) {
                            Ok(b) => {
                                backend = b;
                                if should_persist_hardware_state(&sysfs) {
                                    let _ = update_hardware_state(&state_dir(), |st| {
                                        st.profile = Some(p);
                                    });
                                }
                            }
                            Err(e) => return (1, format!("error: {e}")),
                        }
                    }
                    let res = json!({
                        "ok": true,
                        "dry_run": dry_run,
                        "backend": backend,
                        "detail": format!("profile -> {}", p.as_str())
                    });
                    let out = if as_json {
                        serde_json::to_string_pretty(&res).unwrap_or_default()
                    } else {
                        format!(
                            "profile -> {} via {backend}{}",
                            p.as_str(),
                            if dry_run { " (dry run)" } else { "" }
                        )
                    };
                    (0, out)
                }
                Err(e) => (1, format!("error: {e}")),
            },
        },
        Command::Battery(bargs) => match bargs.sub {
            BatterySub::Limit { percent, dry_run } => {
                if let Err(e) = asusius_core::validate_charge_limit(percent) {
                    return (1, format!("error: {e}"));
                }
                let mut backend = "sysfs";
                if !dry_run {
                    match set_battery_threshold_preferred(&sysfs, percent) {
                        Ok(b) => {
                            backend = b;
                            if should_persist_hardware_state(&sysfs) {
                                if percent < 100 {
                                    clear_one_shot_charge_state(&state_dir());
                                }
                                let _ = update_hardware_state(&state_dir(), |st| {
                                    st.battery_limit = Some(percent);
                                });
                            }
                        }
                        Err(e) => return (1, format!("error: {e}")),
                    }
                }
                let res = json!({
                    "ok": true,
                    "dry_run": dry_run,
                    "backend": backend,
                    "detail": format!("charge limit -> {percent}%")
                });
                let out = if as_json {
                    serde_json::to_string_pretty(&res).unwrap_or_default()
                } else {
                    format!(
                        "charge limit -> {percent}% via {backend}{}",
                        if dry_run { " (dry run)" } else { "" }
                    )
                };
                (0, out)
            }
        },
        Command::Culprits => {
            let rep = if sysfs.is_fake() || env::var_os("ASUSIUS_FAKE_WORLD").is_some() {
                detect_dgpu_culprits_with(&sysfs, &asusius_sys::nvml::NoopNvml)
            } else {
                let prov = NvidiaSmiFallbackProvider::default();
                detect_dgpu_culprits_with(&sysfs, &prov)
            };
            let out = if as_json {
                serde_json::to_string_pretty(&rep).unwrap_or_default()
            } else if !rep.present {
                rep.note
            } else if !rep.dgpu_active {
                format!(
                    "dGPU ({}) is {} ({})",
                    rep.pci_addr.as_deref().unwrap_or("?"),
                    rep.runtime_status.as_deref().unwrap_or("unknown"),
                    rep.note
                )
            } else if rep.culprits.is_empty() {
                rep.note
            } else {
                let pwr_str = rep
                    .power_w
                    .map(|w| format!(" ({w:.1} W)"))
                    .unwrap_or_default();
                let mut lines = vec![format!(
                    "dGPU ({}) active{}:",
                    rep.pci_addr.as_deref().unwrap_or("?"),
                    pwr_str
                )];
                for c in rep.culprits {
                    lines.push(format!(
                        "  PID {:<6} {:<20} ~{:.1}W  {}",
                        c.pid, c.name, c.estimated_penalty_w, c.reason
                    ));
                }
                lines.join("\n")
            };
            (0, out)
        }
        Command::Scenarios(sargs) => {
            let cfg = AppConfig::load(Some(&cli_config_path(&sysfs))).unwrap_or_default();
            let list = cfg.all_scenarios();
            match sargs.sub {
                ScenarioSub::List => {
                    let out = if as_json {
                        serde_json::to_string_pretty(&list).unwrap_or_default()
                    } else {
                        list.iter()
                            .map(|s| format!("{:<15} {} ({})", s.id, s.name, s.profile.as_str()))
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    (0, out)
                }
                ScenarioSub::Show { id } => match list.into_iter().find(|s| s.id == id) {
                    Some(s) => (0, serde_json::to_string_pretty(&s).unwrap_or_default()),
                    None => (1, format!("error: unknown scenario '{id}'")),
                },
                ScenarioSub::Apply { id, dry_run } => match list.into_iter().find(|s| s.id == id) {
                    Some(s) => {
                        if !dry_run && should_persist_hardware_state(&sysfs) {
                            if let Some(res) = try_delegate_scenario_ipc(
                                &runtime_dir().join("ipc.sock"),
                                IpcOp::ApplyScenario,
                                json!({ "id": s.id }),
                            ) {
                                match res {
                                    Ok(data) => {
                                        return (
                                            0,
                                            serde_json::to_string_pretty(&data).unwrap_or_default(),
                                        );
                                    }
                                    Err(e) => return (1, format!("error: {e}")),
                                }
                            }
                        }
                        let caps = scenario_capabilities_from_sysfs(&sysfs, true);
                        let mut plan = asusius_core::build_scenario_plan(&s, &caps);
                        let now_u = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        let prev_ppt_limits = if s.ppt_limits.is_empty() {
                            BTreeMap::new()
                        } else {
                            sysfs
                                .get_limits()
                                .unwrap_or_default()
                                .into_iter()
                                .filter(|l| s.ppt_limits.contains_key(&l.name))
                                .filter_map(|l| l.current.map(|c| (l.name, c)))
                                .collect()
                        };
                        let mut snap = asusius_core::ScenarioSnapshot {
                            version: asusius_core::ScenarioSnapshot::VERSION,
                            scenario_id: s.id.clone(),
                            source: "cli".into(),
                            owner: Some(asusius_core::ScenarioOwner::Cli),
                            activated_ts: now_u,
                            pid: None,
                            prev_profile: sysfs.get_profile().ok(),
                            prev_cpu_epp: s.cpu_epp.as_ref().and_then(|_| sysfs.get_cpu_epp()),
                            prev_turbo_boost: s.turbo_boost.and_then(|_| sysfs.get_turbo_boost()),
                            prev_ppt_limits,
                            prev_kbd_brightness: s
                                .kbd_brightness
                                .and_then(|_| sysfs.get_kbd_brightness().ok().map(|b| b.0)),
                            prev_charge_limit: s
                                .charge_limit
                                .and_then(|_| sysfs.get_battery_threshold().ok()),
                            ..Default::default()
                        };
                        if !dry_run {
                            let snap_path = scenario_state_dir(&sysfs).join("active-scenario.json");
                            if let Err(e) =
                                asusius_core::config::save_recovery_snapshot(&snap_path, &snap)
                            {
                                return (
                                    1,
                                    format!(
                                        "error: Couldn’t save previous settings. Nothing changed. ({e})"
                                    ),
                                );
                            }
                            if let Err(e) = sysfs.set_profile(s.profile) {
                                return (1, format!("error: {e}"));
                            }
                            snap.applied_profile = Some(s.profile);
                            plan.set_field_status(
                                "profile",
                                asusius_core::ScenarioFieldStatus::Applied,
                                None,
                            );
                            if let Some(ref epp) = s.cpu_epp {
                                if caps.cpu_epp {
                                    match sysfs.set_cpu_epp(epp) {
                                        Ok(()) => {
                                            snap.applied_cpu_epp = Some(epp.clone());
                                            plan.set_field_status(
                                                "cpu_epp",
                                                asusius_core::ScenarioFieldStatus::Applied,
                                                None,
                                            );
                                        }
                                        Err(e) => {
                                            snap.prev_cpu_epp = None;
                                            plan.set_field_status(
                                                "cpu_epp",
                                                asusius_core::ScenarioFieldStatus::Failed,
                                                Some(e.to_string()),
                                            );
                                        }
                                    }
                                } else {
                                    snap.prev_cpu_epp = None;
                                    plan.set_field_status(
                                        "cpu_epp",
                                        asusius_core::ScenarioFieldStatus::Unchanged,
                                        None,
                                    );
                                }
                            }
                            if let Some(boost) = s.turbo_boost {
                                if caps.turbo_boost {
                                    match sysfs.set_turbo_boost(boost) {
                                        Ok(()) => {
                                            snap.applied_turbo_boost = Some(boost);
                                            plan.set_field_status(
                                                "turbo_boost",
                                                asusius_core::ScenarioFieldStatus::Applied,
                                                None,
                                            );
                                        }
                                        Err(e) => {
                                            snap.prev_turbo_boost = None;
                                            plan.set_field_status(
                                                "turbo_boost",
                                                asusius_core::ScenarioFieldStatus::Failed,
                                                Some(e.to_string()),
                                            );
                                        }
                                    }
                                } else {
                                    snap.prev_turbo_boost = None;
                                    plan.set_field_status(
                                        "turbo_boost",
                                        asusius_core::ScenarioFieldStatus::Unchanged,
                                        None,
                                    );
                                }
                            }
                            if let Some(lim) = s.charge_limit {
                                if caps.charge_limit {
                                    match sysfs.set_battery_threshold(lim) {
                                        Ok(()) => {
                                            snap.applied_charge_limit = Some(lim);
                                            plan.set_field_status(
                                                "charge_limit",
                                                asusius_core::ScenarioFieldStatus::Applied,
                                                None,
                                            );
                                        }
                                        Err(e) => {
                                            snap.prev_charge_limit = None;
                                            plan.set_field_status(
                                                "charge_limit",
                                                asusius_core::ScenarioFieldStatus::Failed,
                                                Some(e.to_string()),
                                            );
                                        }
                                    }
                                } else {
                                    snap.prev_charge_limit = None;
                                }
                            }
                            if let Some(kb) = s.kbd_brightness {
                                if caps.kbd_brightness {
                                    match sysfs.set_kbd_brightness(kb) {
                                        Ok(()) => {
                                            snap.applied_kbd_brightness = Some(kb);
                                            plan.set_field_status(
                                                "kbd_brightness",
                                                asusius_core::ScenarioFieldStatus::Applied,
                                                None,
                                            );
                                        }
                                        Err(e) => {
                                            snap.prev_kbd_brightness = None;
                                            plan.set_field_status(
                                                "kbd_brightness",
                                                asusius_core::ScenarioFieldStatus::Failed,
                                                Some(e.to_string()),
                                            );
                                        }
                                    }
                                } else {
                                    snap.prev_kbd_brightness = None;
                                }
                            }
                            for (k, &v) in &s.ppt_limits {
                                let fkey = format!("ppt:{k}");
                                if caps.available_ppt_limits.contains(k) {
                                    match sysfs.set_limit(k, v) {
                                        Ok(()) => {
                                            snap.applied_ppt_limits.insert(k.clone(), v);
                                            plan.set_field_status(
                                                &fkey,
                                                asusius_core::ScenarioFieldStatus::Applied,
                                                None,
                                            );
                                        }
                                        Err(e) => {
                                            snap.prev_ppt_limits.remove(k);
                                            plan.set_field_status(
                                                &fkey,
                                                asusius_core::ScenarioFieldStatus::Failed,
                                                Some(e.to_string()),
                                            );
                                        }
                                    }
                                } else {
                                    snap.prev_ppt_limits.remove(k);
                                }
                            }
                            let _ = asusius_core::config::save_recovery_snapshot(&snap_path, &snap);
                        }
                        let summary = plan.summary_line();
                        let payload = json!({
                            "ok": true,
                            "dry_run": dry_run,
                            "scenario": s.id,
                            "profile": s.profile.as_str(),
                            "charge_limit": s.charge_limit,
                            "summary": summary,
                            "plan": plan,
                        });
                        (
                            0,
                            serde_json::to_string_pretty(&payload).unwrap_or_default(),
                        )
                    }
                    None => (1, format!("error: unknown scenario '{id}'")),
                },
                ScenarioSub::Restore { dry_run } => {
                    if !dry_run && should_persist_hardware_state(&sysfs) {
                        if let Some(res) = try_delegate_scenario_ipc(
                            &runtime_dir().join("ipc.sock"),
                            IpcOp::RestoreScenario,
                            json!({}),
                        ) {
                            match res {
                                Ok(data) => {
                                    let out = if as_json {
                                        serde_json::to_string_pretty(&data).unwrap_or_default()
                                    } else {
                                        "Restored previous settings.".into()
                                    };
                                    return (0, out);
                                }
                                Err(e) => return (1, format!("error: {e}")),
                            }
                        }
                    }
                    let snap_path = scenario_state_dir(&sysfs).join("active-scenario.json");
                    if !snap_path.exists() {
                        let out = if as_json {
                            serde_json::to_string_pretty(
                                &json!({"ok": true, "dry_run": dry_run, "restored": false}),
                            )
                            .unwrap_or_default()
                        } else {
                            "no active scenario snapshot to restore".into()
                        };
                        return (0, out);
                    }
                    let mut restored = false;
                    let mut exit_code = 0;
                    let mut report = asusius_core::ScenarioRestoreReport::default();
                    let mut parse_err: Option<String> = None;
                    if !dry_run {
                        let text = match fs::read_to_string(&snap_path) {
                            Ok(t) => t,
                            Err(e) => {
                                return (
                                    1,
                                    format!("error: failed to read {}: {e}", snap_path.display()),
                                );
                            }
                        };
                        match serde_json::from_str::<asusius_core::ScenarioSnapshot>(&text) {
                            Ok(snap) => {
                                report.scenario_id = snap.scenario_id.clone();
                                if let Some(p) = snap.prev_profile {
                                    let cur = sysfs.get_profile().ok();
                                    if let (Some(exp), Some(obs)) = (snap.applied_profile, cur) {
                                        if obs != exp {
                                            report.conflicts.push(
                                                asusius_core::ScenarioFieldConflict {
                                                    field: "profile".into(),
                                                    previous: p.as_str().into(),
                                                    expected_applied: exp.as_str().into(),
                                                    observed_current: obs.as_str().into(),
                                                },
                                            );
                                        } else if let Err(e) = sysfs.set_profile(p) {
                                            report
                                                .failed_fields
                                                .push(("profile".into(), e.to_string()));
                                        } else {
                                            report.restored_fields.push("profile".into());
                                        }
                                    } else if let Err(e) = sysfs.set_profile(p) {
                                        report
                                            .failed_fields
                                            .push(("profile".into(), e.to_string()));
                                    } else {
                                        report.restored_fields.push("profile".into());
                                    }
                                }
                                if let Some(ref epp) = snap.prev_cpu_epp {
                                    let cur = sysfs.get_cpu_epp();
                                    if let (Some(ref exp), Some(obs)) = (&snap.applied_cpu_epp, cur)
                                    {
                                        if &obs != exp {
                                            report.conflicts.push(
                                                asusius_core::ScenarioFieldConflict {
                                                    field: "cpu_epp".into(),
                                                    previous: epp.clone(),
                                                    expected_applied: exp.clone(),
                                                    observed_current: obs,
                                                },
                                            );
                                        } else if let Err(e) = sysfs.set_cpu_epp(epp) {
                                            report
                                                .failed_fields
                                                .push(("cpu_epp".into(), e.to_string()));
                                        } else {
                                            report.restored_fields.push("cpu_epp".into());
                                        }
                                    } else if let Err(e) = sysfs.set_cpu_epp(epp) {
                                        report
                                            .failed_fields
                                            .push(("cpu_epp".into(), e.to_string()));
                                    } else {
                                        report.restored_fields.push("cpu_epp".into());
                                    }
                                }
                                if let Some(boost) = snap.prev_turbo_boost {
                                    let cur = sysfs.get_turbo_boost();
                                    if let (Some(exp), Some(obs)) = (snap.applied_turbo_boost, cur)
                                    {
                                        if obs != exp {
                                            report.conflicts.push(
                                                asusius_core::ScenarioFieldConflict {
                                                    field: "turbo_boost".into(),
                                                    previous: boost.to_string(),
                                                    expected_applied: exp.to_string(),
                                                    observed_current: obs.to_string(),
                                                },
                                            );
                                        } else if let Err(e) = sysfs.set_turbo_boost(boost) {
                                            report
                                                .failed_fields
                                                .push(("turbo_boost".into(), e.to_string()));
                                        } else {
                                            report.restored_fields.push("turbo_boost".into());
                                        }
                                    } else if let Err(e) = sysfs.set_turbo_boost(boost) {
                                        report
                                            .failed_fields
                                            .push(("turbo_boost".into(), e.to_string()));
                                    } else {
                                        report.restored_fields.push("turbo_boost".into());
                                    }
                                }
                                if let Some(lim) = snap.prev_charge_limit {
                                    let cur = sysfs.get_battery_threshold().ok();
                                    if let (Some(exp), Some(obs)) = (snap.applied_charge_limit, cur)
                                    {
                                        if obs != exp {
                                            report.conflicts.push(
                                                asusius_core::ScenarioFieldConflict {
                                                    field: "charge_limit".into(),
                                                    previous: lim.to_string(),
                                                    expected_applied: exp.to_string(),
                                                    observed_current: obs.to_string(),
                                                },
                                            );
                                        } else if let Err(e) = sysfs.set_battery_threshold(lim) {
                                            report
                                                .failed_fields
                                                .push(("charge_limit".into(), e.to_string()));
                                        } else {
                                            report.restored_fields.push("charge_limit".into());
                                        }
                                    } else if let Err(e) = sysfs.set_battery_threshold(lim) {
                                        report
                                            .failed_fields
                                            .push(("charge_limit".into(), e.to_string()));
                                    } else {
                                        report.restored_fields.push("charge_limit".into());
                                    }
                                }
                                if let Some(kb) = snap.prev_kbd_brightness {
                                    let cur = sysfs.get_kbd_brightness().ok().map(|b| b.0);
                                    if let (Some(exp), Some(obs)) =
                                        (snap.applied_kbd_brightness, cur)
                                    {
                                        if obs != exp {
                                            report.conflicts.push(
                                                asusius_core::ScenarioFieldConflict {
                                                    field: "kbd_brightness".into(),
                                                    previous: kb.to_string(),
                                                    expected_applied: exp.to_string(),
                                                    observed_current: obs.to_string(),
                                                },
                                            );
                                        } else if let Err(e) = sysfs.set_kbd_brightness(kb) {
                                            report
                                                .failed_fields
                                                .push(("kbd_brightness".into(), e.to_string()));
                                        } else {
                                            report.restored_fields.push("kbd_brightness".into());
                                        }
                                    } else if let Err(e) = sysfs.set_kbd_brightness(kb) {
                                        report
                                            .failed_fields
                                            .push(("kbd_brightness".into(), e.to_string()));
                                    } else {
                                        report.restored_fields.push("kbd_brightness".into());
                                    }
                                }
                                if !snap.prev_ppt_limits.is_empty() {
                                    let cur_lims: BTreeMap<String, i64> = sysfs
                                        .get_limits()
                                        .unwrap_or_default()
                                        .into_iter()
                                        .filter_map(|l| l.current.map(|c| (l.name, c)))
                                        .collect();
                                    for (k, &v) in &snap.prev_ppt_limits {
                                        let fkey = format!("ppt:{k}");
                                        if let (Some(&exp), Some(&obs)) =
                                            (snap.applied_ppt_limits.get(k), cur_lims.get(k))
                                        {
                                            if obs != exp {
                                                report.conflicts.push(
                                                    asusius_core::ScenarioFieldConflict {
                                                        field: fkey,
                                                        previous: v.to_string(),
                                                        expected_applied: exp.to_string(),
                                                        observed_current: obs.to_string(),
                                                    },
                                                );
                                                continue;
                                            }
                                        }
                                        if let Err(e) = sysfs.set_limit(k, v) {
                                            report.failed_fields.push((fkey, e.to_string()));
                                        } else {
                                            report.restored_fields.push(fkey);
                                        }
                                    }
                                }
                                if report.failed_fields.is_empty() {
                                    restored = true;
                                    let _ = fs::remove_file(&snap_path);
                                } else {
                                    exit_code = 1;
                                    let failed_keys: BTreeSet<String> = report
                                        .failed_fields
                                        .iter()
                                        .map(|(k, _)| k.clone())
                                        .collect();
                                    let remaining = snap
                                        .unresolved_only(&failed_keys)
                                        .unwrap_or_else(|| snap.clone());
                                    let _ = asusius_core::config::save_recovery_snapshot(
                                        &snap_path, &remaining,
                                    );
                                }
                            }
                            Err(e) => {
                                exit_code = 1;
                                let now_u = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map(|d| d.as_secs())
                                    .unwrap_or(0);
                                let saved = asusius_core::config::preserve_malformed_snapshot(
                                    &snap_path, now_u,
                                );
                                parse_err = Some(match saved {
                                    Some(p) => format!(
                                        "malformed recovery snapshot preserved at {} ({e})",
                                        p.display()
                                    ),
                                    None => format!("malformed recovery snapshot ({e})"),
                                });
                            }
                        }
                    } else {
                        restored = true;
                    }
                    let payload = json!({
                        "ok": exit_code == 0,
                        "dry_run": dry_run,
                        "restored": restored,
                        "restored_fields": report.restored_fields,
                        "conflicts": report.conflicts,
                        "failed_fields": report.failed_fields,
                        "error": parse_err,
                    });
                    (
                        exit_code,
                        serde_json::to_string_pretty(&payload).unwrap_or_default(),
                    )
                }
            }
        }
        Command::Analytics(aargs) => {
            let store = AnalyticsStore::new(state_dir().join("power_analytics.jsonl"));
            let since_s = parse_since_window(&aargs.since);
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let cutoff = since_s.map(|secs| now - secs);
            let samples = store.read_since(cutoff, 5000).unwrap_or_default();
            let summary = summarize_samples(&samples, None, None);
            let fmt = aargs.format.to_ascii_lowercase();
            let out = if as_json || fmt == "json" {
                serde_json::to_string_pretty(&summary).unwrap_or_default()
            } else if fmt == "csv" {
                let mut rows =
                    vec!["ts,on_ac,battery_pct,watts,dgpu_active,profile,scenario".to_string()];
                for s in &samples {
                    rows.push(format!(
                        "{:.0},{},{},{},{},{},{}",
                        s.ts,
                        s.on_ac,
                        s.battery_pct.map_or(String::new(), |v| format!("{v:.1}")),
                        s.watts.map_or(String::new(), |v| format!("{v:.2}")),
                        s.dgpu_active,
                        s.profile.as_deref().unwrap_or(""),
                        s.scenario.as_deref().unwrap_or("")
                    ));
                }
                rows.join("\n")
            } else {
                format!(
                    "Samples: {} (discharging: {})\nAvg discharge: {}\ndGPU active avg: {} | sleeping avg: {}",
                    summary.total_samples,
                    summary.discharging_samples,
                    fmt_opt_f64(summary.avg_discharge_watts, 2, " W"),
                    fmt_opt_f64(summary.dgpu_active_avg_watts, 2, " W"),
                    fmt_opt_f64(summary.dgpu_sleeping_avg_watts, 2, " W"),
                )
            };
            (0, out)
        }
        Command::Watch => {
            let sock = runtime_dir().join("ipc.sock");
            let Ok(mut stream) = UnixStream::connect(&sock) else {
                return (1, format!("error: cannot connect to {}", sock.display()));
            };
            let req = json!({"v": 1, "id": "cli-watch", "op": IpcOp::Subscribe, "params": {}});
            let _ = writeln!(stream, "{req}");
            let reader = BufReader::new(stream);
            for line in reader.lines().map_while(Result::ok) {
                println!("{line}");
            }
            let _ = IpcRequest {
                v: 1,
                id: "cli-watch".into(),
                op: IpcOp::Subscribe,
                params: Value::Null,
            };
            (0, String::new())
        }
        Command::Agent(aargs) => commands::agent_services::run_agent(aargs, &sysfs, as_json),
        Command::Services(sargs) => commands::agent_services::run_services(sargs, &sysfs, as_json),
        Command::Updates(uargs) => commands::updates::run_updates(uargs, &sysfs, as_json),
        Command::Limit(largs) => commands::power_auto_kbd::run_limit(largs, &sysfs, as_json),
        Command::Attr(aargs) => commands::power_auto_kbd::run_attr(aargs, &sysfs, as_json),
        Command::Daemon(dargs) => commands::power_auto_kbd::run_daemon(dargs, &sysfs, as_json),
        Command::Automation(aargs) => {
            commands::power_auto_kbd::run_automation(aargs, &sysfs, as_json)
        }
        Command::Kbd(kargs) => commands::power_auto_kbd::run_kbd(kargs, &sysfs, as_json),
        Command::Mcp(margs) => {
            if margs.print_config {
                let (cmd, args) = resolve_mcp_launcher();
                let snippet = json!({
                    "mcpServers": {
                        "asusius": {
                            "command": cmd,
                            "args": args,
                        }
                    }
                });
                return (
                    0,
                    serde_json::to_string_pretty(&snippet).unwrap_or_default(),
                );
            }
            let mut srv = McpServer::new(sysfs);
            (srv.serve_stdio(), String::new())
        }
    }
}

pub fn probe_capabilities_live(
    sysfs: &SysfsBackend,
) -> (
    BTreeMap<Capability, CapStatus>,
    BTreeMap<Capability, String>,
) {
    let mut caps = sysfs.probe();
    let mut backends: BTreeMap<Capability, String> = caps
        .iter()
        .filter(|(_, v)| v.available)
        .map(|(k, _)| {
            let label = if *k == Capability::KbdRgb {
                if sysfs.has_kbd_rgb_sysfs() {
                    "sysfs (asusius-helper)"
                } else if sysfs.has_hid_aura() {
                    "hidraw (aura)"
                } else {
                    "sysfs"
                }
            } else {
                "sysfs"
            };
            (*k, label.to_string())
        })
        .collect();
    if sysfs.is_fake() {
        return (caps, backends);
    }
    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        rt.block_on(async {
            if let Ok(Ok(d)) =
                tokio::time::timeout(Duration::from_millis(800), ZbusTransport::system()).await
            {
                if let Ok(gs) = d.get_gpu_status().await {
                    caps.insert(Capability::GpuMode, CapStatus::ok());
                    backends.insert(Capability::GpuMode, gs.backend.display_name().into());
                }
                // Direct sysfs stays primary whenever supported; optional asusd fills gaps
                // (older kernels, ROG per-key RGB, AniMe Matrix, Slash Lighting).
                if d.asusd_available().await {
                    if !caps.get(&Capability::KbdRgb).is_some_and(|c| c.available)
                        && d.get_kbd_rgb().await.is_ok()
                    {
                        caps.insert(Capability::KbdRgb, CapStatus::ok());
                        backends.insert(Capability::KbdRgb, "asusd (optional)".into());
                    }
                    if !caps
                        .get(&Capability::FanCurves)
                        .is_some_and(|c| c.available)
                        && d.get_fan_curves(Profile::Balanced).await.is_ok()
                    {
                        caps.insert(Capability::FanCurves, CapStatus::ok());
                        backends.insert(Capability::FanCurves, "asusd (optional)".into());
                    }
                    if !caps
                        .get(&Capability::FirmwareAttributes)
                        .is_some_and(|c| c.available)
                        && d.get_platform_attr("panel_overdrive").await.is_ok()
                    {
                        caps.insert(Capability::FirmwareAttributes, CapStatus::ok());
                        backends.insert(Capability::FirmwareAttributes, "asusd (optional)".into());
                    }
                    if !caps.get(&Capability::Profile).is_some_and(|c| c.available)
                        && d.get_profile().await.is_ok()
                    {
                        caps.insert(Capability::Profile, CapStatus::ok());
                        backends.insert(Capability::Profile, "asusd (optional)".into());
                    }
                }
            }
        });
    }
    (caps, backends)
}

pub fn build_hardware_report(sysfs: &SysfsBackend, ctx: &RedactContext) -> Value {
    let dmi = sysfs.read_dmi_safe();
    let reg = QuirkRegistry::embedded().expect("embedded quirks valid");
    let quirk = reg.match_dmi(&dmi);
    let (caps, backends) = probe_capabilities_live(sysfs);
    let mut cap_map = serde_json::Map::new();
    for (k, v) in caps {
        cap_map.insert(
            k.as_str().into(),
            json!({
                "available": v.available,
                "backend": backends.get(&k).cloned(),
                "reason": redact_hardware_report(&v.reason, ctx),
            }),
        );
    }
    let gpus: Vec<Value> = sysfs
        .display_devices()
        .into_iter()
        .map(|d| {
            json!({
                "vendor": d.vendor,
                "device": d.device,
                "driver": d.driver,
            })
        })
        .collect();

    let mut tools = Value::Null;
    if !sysfs.is_fake() {
        let resolved_helper = asusius_sys::sysfs::resolve_helper_bin(None);
        let helper_path = resolved_helper
            .exists()
            .then(|| resolved_helper.display().to_string());
        let local_helper = find_local_helper_bin(&resolved_helper);
        let helper_status = inspect_helper_parity(
            &resolved_helper,
            local_helper.as_deref(),
            Path::new("/usr/share/polkit-1/actions/io.github.hamzagouda.asusius.policy"),
        );
        let daemon_health = probe_daemon_health();
        let kbd_mode_path = sysfs.kbd_dir().join("kbd_rgb_mode");
        let kbd_rgb_mode_writable = kbd_mode_path.exists() && is_path_writable(&kbd_mode_path);
        let kbd_rgb_state_writable = sysfs.is_kbd_rgb_state_writable();
        let kbd_brightness_writable = sysfs.is_kbd_brightness_writable();
        let charge_threshold_writable = sysfs.is_battery_threshold_writable();
        let prof_path = sysfs.profile_path();
        let platform_profile_writable = prof_path.exists() && is_path_writable(&prof_path);
        let dgpu_power = sysfs
            .display_devices()
            .into_iter()
            .find(|d| d.vendor.eq_ignore_ascii_case("0x10de"))
            .map(|d| {
                let (rt, ps) = asusius_sys::sysfs::SysfsBackend::runtime_state(&d.dir);
                json!({
                    "pci_addr": d.addr,
                    "runtime_status": rt,
                    "power_state": ps,
                })
            })
            .unwrap_or(Value::Null);

        let ext_uuid = "asusius-quick@hamza-gouda";
        let mut ext_dirs = Vec::new();
        if let Ok(xdg) = env::var("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                ext_dirs.push(
                    Path::new(&xdg)
                        .join("gnome-shell/extensions")
                        .join(ext_uuid),
                );
            }
        }
        if let Ok(home) = env::var("HOME") {
            if !home.is_empty() {
                ext_dirs.push(
                    Path::new(&home)
                        .join(".local/share/gnome-shell/extensions")
                        .join(ext_uuid),
                );
            }
        }
        ext_dirs.push(Path::new("/usr/share/gnome-shell/extensions").join(ext_uuid));
        ext_dirs.push(Path::new("/usr/local/share/gnome-shell/extensions").join(ext_uuid));
        let extension_installed = ext_dirs.iter().any(|d| d.join("metadata.json").is_file());

        let ppd_active = probe_systemctl_active("power-profiles-daemon.service", false)
            .filter(|s| s == "active")
            .or_else(|| probe_systemctl_active("tuned-ppd.service", false));
        let asusd_active = probe_systemctl_active("asusd.service", false);
        let asusd_is_active = asusd_active.as_deref() == Some("active");
        let asusd_coexistence = asusd_is_active
            .then(|| asusius_sys::sysfs::read_asusd_coexistence_warning(sysfs.root()))
            .flatten();
        let standalone_battery_warnings = check_standalone_battery_diagnostics(
            asusd_is_active,
            &state_dir(),
            sysfs.root(),
            charge_threshold_writable,
        );
        let hidraw_aura: Vec<Value> = sysfs
            .discover_asus_hid_devices()
            .into_iter()
            .map(|d| {
                json!({
                    "hidraw_name": d.hidraw_name,
                    "kind": d.kind,
                    "product_id": format!("0x{:04x}", d.product_id),
                    "aura_report_id": d.aura_report_id.map(|r| format!("0x{r:02x}")),
                    "writable": d.writable,
                })
            })
            .collect();

        tools = json!({
            "asusctl": probe_cmd_first_line("asusctl", &["--version"], ctx),
            "cardwire": probe_cmd_first_line("cardwire", &["--version"], ctx),
            "supergfxctl": probe_cmd_first_line("supergfxctl", &["--version"], ctx),
            "gnome_shell": probe_cmd_first_line("gnome-shell", &["--version"], ctx),
            "polkit_helper": helper_path,
            "helper_status": helper_status,
            "daemon_health": daemon_health,
            "asusd_coexistence": asusd_coexistence,
            "standalone_battery_warnings": standalone_battery_warnings,
            "hidraw_aura": hidraw_aura,
            "sysfs_perms": {
                "platform_profile_writable": platform_profile_writable,
                "kbd_rgb_mode_writable": kbd_rgb_mode_writable,
                "kbd_rgb_state_writable": kbd_rgb_state_writable,
                "kbd_brightness_writable": kbd_brightness_writable,
                "charge_threshold_writable": charge_threshold_writable,
            },
            "dgpu_power": dgpu_power,
            "extension_installed": extension_installed,
            "services": {
                "asusd": asusd_active,
                "cardwired": probe_systemctl_active("cardwired.service", false),
                "supergfxd": probe_systemctl_active("supergfxd.service", false),
                "power_profiles": ppd_active,
                "asusiusd": probe_systemctl_active("asusiusd.service", true),
            }
        });
    }

    let mut raw = json!({
        "asusius_version": VERSION,
        "mode": if sysfs.is_fake() { "fake" } else { "hardware" },
        "os": read_os_pretty(sysfs.root()),
        "kernel": read_kernel_release(),
        "machine": env::consts::ARCH,
        "desktop": env::var("XDG_CURRENT_DESKTOP").ok().map(|s| redact_hardware_report(&s, ctx)),
        "session_type": env::var("XDG_SESSION_TYPE").ok().map(|s| redact_hardware_report(&s, ctx)),
        "dmi": {
            "sys_vendor": redact_hardware_report(&dmi.sys_vendor, ctx),
            "product_name": redact_hardware_report(&dmi.product_name, ctx),
            "product_family": redact_hardware_report(&dmi.product_family, ctx),
            "board_name": redact_hardware_report(&dmi.board_name, ctx),
            "bios_version": redact_hardware_report(&dmi.bios_version, ctx),
        },
        "matched_quirk": {
            "id": quirk.id,
            "family": quirk.family,
            "cpu_platform": quirk.cpu_platform,
            "firmware_driver": quirk.firmware_driver,
            "rgb_topology": quirk.rgb_topology,
        },
        "tools": tools,
        "gpus": gpus,
        "capabilities": cap_map,
    });
    redact_json_strings(&mut raw, ctx);
    raw
}

fn redact_json_strings(val: &mut Value, ctx: &RedactContext) {
    match val {
        Value::String(s) => {
            *s = redact_hardware_report(s, ctx);
        }
        Value::Array(arr) => {
            for item in arr {
                redact_json_strings(item, ctx);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                redact_json_strings(v, ctx);
            }
        }
        _ => {}
    }
}

fn probe_cmd_first_line(bin: &str, args: &[&str], ctx: &RedactContext) -> Option<String> {
    let out = std::process::Command::new(bin)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return None;
    }
    Some(redact_hardware_report(first, ctx))
}

fn probe_systemctl_active(unit: &str, user: bool) -> Option<String> {
    let mut cmd = std::process::Command::new("systemctl");
    if user {
        cmd.arg("--user");
    }
    let out = cmd
        .args(["is-active", unit])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        let el = err.lines().next().unwrap_or("").trim();
        if el.is_empty() {
            return None;
        }
        return Some(el.to_string());
    }
    Some(line.to_string())
}

fn sha256_file(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(path).ok()?;
    let digest = Sha256::digest(&bytes);
    Some(hex::encode(digest))
}

fn probe_helper_version(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let out = std::process::Command::new(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next()?.trim();
    if first.is_empty() {
        None
    } else {
        Some(first.to_string())
    }
}

fn parse_policy_exec_path(xml: &str) -> Option<String> {
    let key = "org.freedesktop.policykit.exec.path";
    let pos = xml.find(key)?;
    let rest = &xml[pos + key.len()..];
    let gt = rest.find('>')?;
    let after = &rest[gt + 1..];
    let lt = after.find("</annotate>")?;
    let val = after[..lt].trim();
    (!val.is_empty()).then(|| val.to_string())
}

fn find_local_helper_bin(system_helper: &Path) -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(home) = env::var("HOME") {
        if !home.is_empty() {
            candidates.push(Path::new(&home).join(".local/share/asusius/bin/asusius-helper"));
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("asusius-helper"));
        }
    }
    candidates
        .into_iter()
        .find(|p| p.is_file() && p != system_helper)
}

/// Compare the resolved system helper against any local user helper and polkit action policy.
pub fn inspect_helper_parity(
    sys_helper: &Path,
    local_helper: Option<&Path>,
    policy_path: &Path,
) -> Value {
    let sys_exists = sys_helper.is_file();
    let sys_sha = sys_exists.then(|| sha256_file(sys_helper)).flatten();
    let sys_ver = sys_exists
        .then(|| probe_helper_version(sys_helper))
        .flatten();
    let local_sha = local_helper.and_then(sha256_file);
    let local_ver = local_helper.and_then(probe_helper_version);

    let in_sync = match (sys_sha.as_deref(), local_sha.as_deref()) {
        (Some(s), Some(l)) => s == l,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let policy_xml = fs::read_to_string(policy_path).ok();
    let policy_present = policy_xml.is_some();
    let policy_exec_path = policy_xml.as_deref().and_then(parse_policy_exec_path);
    let policy_matches = policy_exec_path
        .as_deref()
        .is_some_and(|p| Path::new(p) == sys_helper);
    let fix_cmd = (!in_sync)
        .then(|| {
            local_helper.map(|lp| {
                format!(
                    "sudo install -Dm755 {} {}",
                    lp.display(),
                    sys_helper.display()
                )
            })
        })
        .flatten();

    json!({
        "path": sys_exists.then(|| sys_helper.display().to_string()),
        "version": sys_ver,
        "sha256": sys_sha,
        "local_path": local_helper.map(|p| p.display().to_string()),
        "local_version": local_ver,
        "local_sha256": local_sha,
        "in_sync": in_sync,
        "polkit_policy_present": policy_present,
        "polkit_policy_exec_path": policy_exec_path,
        "polkit_policy_matches": policy_matches,
        "fix_cmd": fix_cmd,
    })
}

pub fn check_standalone_battery_diagnostics(
    asusd_active: bool,
    st_dir: &Path,
    sysfs_root: &Path,
    charge_threshold_writable: bool,
) -> Vec<String> {
    if asusd_active {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    let saved = asusius_core::config::load_hardware_state(st_dir);
    match saved.battery_limit {
        None => {
            if let Some(lim) =
                asusius_sys::sysfs::read_asusd_ron_charge_limit(sysfs_root).filter(|&v| v < 100)
            {
                warnings.push(format!(
                    "asusd is inactive and hardware-state.json has battery_limit: None, while /etc/asusd/asusd.ron sets charge_control_end_threshold={lim}% — run `asusius battery limit {lim}` so Asusius persists it across reboots"
                ));
            }
        }
        Some(lim) if !charge_threshold_writable => {
            warnings.push(format!(
                "charge_control_end_threshold is root-only; asusiusd will defer restoring battery_limit={lim}% on boot/resume — install 99-asusius.rules and join group asusius"
            ));
        }
        Some(_) => {}
    }
    warnings
}

fn is_path_writable(path: &Path) -> bool {
    fs::OpenOptions::new().write(true).open(path).is_ok()
}

fn probe_daemon_health() -> Value {
    let mut active_state = None;
    let mut result = None;
    let mut n_restarts = None;
    let mut memory_bytes = None;
    if let Ok(out) = std::process::Command::new("systemctl")
        .args([
            "--user",
            "show",
            "asusiusd.service",
            "-p",
            "ActiveState",
            "-p",
            "Result",
            "-p",
            "NRestarts",
            "-p",
            "MemoryCurrent",
        ])
        .stdin(std::process::Stdio::null())
        .output()
    {
        let txt = String::from_utf8_lossy(&out.stdout);
        for line in txt.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let val = v.trim();
                match k {
                    "ActiveState" if !val.is_empty() => active_state = Some(val.to_string()),
                    "Result" if !val.is_empty() => result = Some(val.to_string()),
                    "NRestarts" => n_restarts = val.parse::<u64>().ok(),
                    "MemoryCurrent" => memory_bytes = val.parse::<u64>().ok(),
                    _ => {}
                }
            }
        }
    }
    let rt = runtime_dir();
    let ipc_reachable =
        rt.join("ipc.sock").exists() && UnixStream::connect(rt.join("ipc.sock")).is_ok();
    let status_val: Option<Value> = fs::read_to_string(rt.join("status.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let effects_error = status_val
        .as_ref()
        .and_then(|v| v["effects"]["error"].as_str())
        .map(ToString::to_string);
    json!({
        "active_state": active_state,
        "result": result,
        "n_restarts": n_restarts,
        "memory_bytes": memory_bytes,
        "ipc_reachable": ipc_reachable,
        "effects_error": effects_error,
    })
}

fn run_doctor(dargs: DoctorArgs, sysfs: &SysfsBackend, as_json: bool) -> (i32, String) {
    if dargs.reset_quirks {
        let override_path = cli_config_dir(sysfs).join("quirks.json");
        let existed = override_path.exists();
        if !dargs.dry_run {
            let _ = fs::remove_file(&override_path);
            if !is_fake_world_env() || sysfs.is_fake() {
                let _ = sysfs.set_profile(Profile::Balanced);
            }
            let _ = fs::remove_file(scenario_state_dir(sysfs).join("active-scenario.json"));
        }
        let plan = json!({
            "action": "reset_quirks",
            "dry_run": dargs.dry_run,
            "removed": existed,
            "path": override_path.display().to_string(),
            "profile": "balanced",
            "clear_scenario_snapshot": true,
        });
        return (0, serde_json::to_string_pretty(&plan).unwrap_or_default());
    }

    let ctx = RedactContext {
        home: env::var("HOME").ok(),
        user: env::var("USER").or_else(|_| env::var("LOGNAME")).ok(),
        hostname: fs::read_to_string("/proc/sys/kernel/hostname")
            .or_else(|_| fs::read_to_string("/etc/hostname"))
            .ok()
            .map(|s| s.trim().to_string()),
        serial_tokens: Vec::new(),
    };
    let report = build_hardware_report(sysfs, &ctx);

    if as_json || (dargs.hardware_report && dargs.format == "json") {
        return (0, serde_json::to_string_pretty(&report).unwrap_or_default());
    }
    if dargs.hardware_report {
        let md = format!(
            "### Anonymized Asusius Hardware Report (`v{}`)\n\
             - **Vendor / Model:** {} {} (`{}`)\n\
             - **BIOS:** {}\n\
             - **Matched Quirk:** `{}` ({})\n\
             - **OS / Kernel:** {} / {} ({})\n\n\
             ```json\n{}\n```",
            VERSION,
            report["dmi"]["sys_vendor"].as_str().unwrap_or("?"),
            report["dmi"]["product_name"].as_str().unwrap_or("?"),
            report["dmi"]["board_name"].as_str().unwrap_or("?"),
            report["dmi"]["bios_version"].as_str().unwrap_or("?"),
            report["matched_quirk"]["id"].as_str().unwrap_or("?"),
            report["matched_quirk"]["family"].as_str().unwrap_or("?"),
            report["os"].as_str().unwrap_or("?"),
            report["kernel"].as_str().unwrap_or("?"),
            report["machine"].as_str().unwrap_or("?"),
            serde_json::to_string_pretty(&report).unwrap_or_default(),
        );
        return (0, md);
    }

    let mut lines = vec![
        format!(
            "Asusius {VERSION} ({})",
            report["mode"].as_str().unwrap_or("?")
        ),
        format!(
            "OS: {} | Kernel: {} ({})",
            report["os"].as_str().unwrap_or("?"),
            report["kernel"].as_str().unwrap_or("?"),
            report["machine"].as_str().unwrap_or("?")
        ),
    ];
    if report["desktop"].is_string() || report["session_type"].is_string() {
        lines.push(format!(
            "Session: {} ({})",
            report["desktop"].as_str().unwrap_or("-"),
            report["session_type"].as_str().unwrap_or("-")
        ));
    }
    lines.push(format!(
        "Hardware: {} {} (BIOS {})",
        report["dmi"]["sys_vendor"].as_str().unwrap_or("?"),
        report["dmi"]["product_name"].as_str().unwrap_or("?"),
        report["dmi"]["bios_version"].as_str().unwrap_or("?")
    ));
    lines.push(format!(
        "Matched quirk: {} ({})",
        report["matched_quirk"]["id"].as_str().unwrap_or("?"),
        report["matched_quirk"]["family"].as_str().unwrap_or("?")
    ));
    if let Some(tools) = report["tools"].as_object() {
        let opt_s =
            |k: &str| -> &str { tools.get(k).and_then(|v| v.as_str()).unwrap_or("missing") };
        lines.push(format!(
            "Tools: asusctl(optional)={} | cardwire={} | supergfxctl(legacy)={} | gnome-shell={}",
            opt_s("asusctl"),
            opt_s("cardwire"),
            opt_s("supergfxctl"),
            opt_s("gnome_shell")
        ));
        if let Some(svcs) = tools.get("services").and_then(|v| v.as_object()) {
            let s_opt = |k: &str| -> &str { svcs.get(k).and_then(|v| v.as_str()).unwrap_or("?") };
            lines.push(format!(
                "Services: asusd(optional)={} | cardwired={} | supergfxd(legacy)={} | ppd={} | asusiusd={}",
                s_opt("asusd"),
                s_opt("cardwired"),
                s_opt("supergfxd"),
                s_opt("power_profiles"),
                s_opt("asusiusd")
            ));
        }
        lines.push(format!(
            "Integration: helper={} | extension={}",
            tools
                .get("polkit_helper")
                .and_then(|v| v.as_str())
                .unwrap_or("not installed"),
            if tools
                .get("extension_installed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                "installed"
            } else {
                "not installed"
            }
        ));
        if let Some(hs) = tools.get("helper_status").and_then(|v| v.as_object()) {
            let in_sync = hs.get("in_sync").and_then(|v| v.as_bool()).unwrap_or(false);
            if !in_sync {
                let sys_p = hs.get("path").and_then(|v| v.as_str()).unwrap_or("missing");
                let sys_v = hs
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unversioned");
                let loc_p = hs.get("local_path").and_then(|v| v.as_str()).unwrap_or("?");
                let loc_v = hs
                    .get("local_version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?");
                let fix = hs
                    .get("fix_cmd")
                    .and_then(|v| v.as_str())
                    .unwrap_or("reinstall asusius-helper");
                lines.push(format!(
                    "  [warn] helper drift: {sys_p} ({sys_v}) differs from {loc_p} ({loc_v}) -> run: {fix}"
                ));
            }
            if !hs
                .get("polkit_policy_present")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                lines.push("  [warn] polkit policy missing: /usr/share/polkit-1/actions/io.github.hamzagouda.asusius.policy".into());
            } else if !hs
                .get("polkit_policy_matches")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                lines.push(format!(
                    "  [warn] polkit policy exec.path mismatch: {:?}",
                    hs.get("polkit_policy_exec_path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("none")
                ));
            }
        }
        if let Some(dh) = tools.get("daemon_health").and_then(|v| v.as_object()) {
            let state = dh
                .get("active_state")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let res = dh.get("result").and_then(|v| v.as_str()).unwrap_or("?");
            let restarts = dh.get("n_restarts").and_then(|v| v.as_u64()).unwrap_or(0);
            let mem_mb = dh
                .get("memory_bytes")
                .and_then(|v| v.as_u64())
                .map(|b| format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0)))
                .unwrap_or_else(|| "?".into());
            let ipc = dh
                .get("ipc_reachable")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            lines.push(format!(
                "Daemon health: state={state} result={res} restarts={restarts} mem={mem_mb} ipc={}",
                if ipc { "ok" } else { "unreachable" }
            ));
            if let Some(err) = dh.get("effects_error").and_then(|v| v.as_str()) {
                lines.push(format!("  [warn] effects error: {err}"));
            }
        }
        if let Some(sp) = tools.get("sysfs_perms").and_then(|v| v.as_object()) {
            let kbd_w = sp
                .get("kbd_rgb_mode_writable")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let kbd_st_w = sp
                .get("kbd_rgb_state_writable")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let kbd_bri_w = sp
                .get("kbd_brightness_writable")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let bat_thr_w = sp
                .get("charge_threshold_writable")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let prof_w = sp
                .get("platform_profile_writable")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let dgpu_rt = tools
                .get("dgpu_power")
                .and_then(|v| v.get("runtime_status"))
                .and_then(|v| v.as_str())
                .unwrap_or("absent");
            let dgpu_ps = tools
                .get("dgpu_power")
                .and_then(|v| v.get("power_state"))
                .and_then(|v| v.as_str())
                .unwrap_or("—");
            lines.push(format!(
                "Sysfs/GPU: platform_profile={} | kbd_rgb_mode={} | kbd_rgb_state={} | kbd_brightness={} | charge_threshold={} | dgpu={dgpu_rt} ({dgpu_ps})",
                if prof_w { "writable" } else { "root-only" },
                if kbd_w { "writable" } else { "root-only" },
                if kbd_st_w { "writable" } else { "root-only" },
                if kbd_bri_w { "writable" } else { "root-only" },
                if bat_thr_w { "writable" } else { "root-only" }
            ));
        }
        if let Some(coex) = tools.get("asusd_coexistence").and_then(|v| v.as_object()) {
            let mut flags = Vec::new();
            if coex.get("change_profile_on_ac").and_then(|v| v.as_bool()) == Some(true) {
                flags.push("change_platform_profile_on_ac");
            }
            if coex
                .get("change_profile_on_battery")
                .and_then(|v| v.as_bool())
                == Some(true)
            {
                flags.push("change_platform_profile_on_battery");
            }
            if !flags.is_empty() {
                lines.push(format!(
                    "  [warn] /etc/asusd/asusd.ron has {} enabled — may fight mode switches and fans (disable in asusd.ron or run Asusius standalone)",
                    flags.join(", ")
                ));
            }
        }
        if let Some(warns) = tools
            .get("standalone_battery_warnings")
            .and_then(|v| v.as_array())
        {
            for w in warns.iter().filter_map(|v| v.as_str()) {
                lines.push(format!("  [warn] {w}"));
            }
        }
    }
    lines.push("Capabilities:".into());
    if let Some(caps) = report["capabilities"].as_object() {
        for (k, info) in caps {
            if info["available"].as_bool().unwrap_or(false) {
                lines.push(format!(
                    "  [ok] {k}: {}",
                    info["backend"].as_str().unwrap_or("sysfs")
                ));
            } else {
                let why = info["reason"].as_str().unwrap_or("unavailable");
                lines.push(format!("  [--] {k}: {why}"));
            }
        }
    }
    (0, lines.join("\n"))
}

fn read_os_pretty(root: &Path) -> String {
    let candidates = [
        root.join("etc/os-release"),
        Path::new("/etc/os-release").to_path_buf(),
    ];
    for p in candidates {
        if let Ok(content) = fs::read_to_string(p) {
            for line in content.lines() {
                if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                    return rest.trim().trim_matches('"').trim_matches('\'').to_string();
                }
            }
        }
    }
    "Linux".into()
}

fn read_kernel_release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

fn fmt_opt_f64(val: Option<f64>, prec: usize, unit: &str) -> String {
    match val {
        Some(v) => format!("{v:.prec$}{unit}"),
        None => "—".into(),
    }
}

fn fmt_opt_i64(val: Option<i64>) -> String {
    match val {
        Some(v) => v.to_string(),
        None => "—".into(),
    }
}

fn resolve_mcp_launcher() -> (String, Vec<String>) {
    if let Ok(home) = env::var("HOME") {
        let user_mcp = Path::new(&home).join(".local/bin/asusius-mcp");
        if user_mcp.is_file() {
            return (user_mcp.display().to_string(), Vec::new());
        }
        let user_cli = Path::new(&home).join(".local/bin/asusius");
        if user_cli.is_file() {
            return (user_cli.display().to_string(), vec!["mcp".into()]);
        }
    }
    if let Ok(exe) = env::current_exe() {
        return (exe.display().to_string(), vec!["mcp".into()]);
    }
    ("asusius".into(), vec!["mcp".into()])
}

pub(crate) fn parse_since_window(text: &str) -> Option<f64> {
    let t = text.trim().to_ascii_lowercase();
    if t.is_empty() || t == "all" {
        return None;
    }
    if t == "today" {
        return Some(86400.0);
    }
    if t == "yesterday" {
        return Some(2.0 * 86400.0);
    }
    if let Some(w) = t.strip_suffix('w').and_then(|n| n.parse::<f64>().ok()) {
        return Some(w * 7.0 * 86400.0);
    }
    if let Some(d) = t.strip_suffix('d').and_then(|n| n.parse::<f64>().ok()) {
        return Some(d * 86400.0);
    }
    if let Some(h) = t.strip_suffix('h').and_then(|n| n.parse::<f64>().ok()) {
        return Some(h * 3600.0);
    }
    if let Some(m) = t.strip_suffix('m').and_then(|n| n.parse::<f64>().ok()) {
        return Some(m * 60.0);
    }
    None
}

pub fn scenario_capabilities_from_sysfs(
    sysfs: &SysfsBackend,
    service_running: bool,
) -> asusius_core::ScenarioCapabilities {
    let available_ppt_limits = sysfs
        .get_limits()
        .unwrap_or_default()
        .into_iter()
        .map(|l| l.name)
        .collect();
    asusius_core::ScenarioCapabilities {
        profile: sysfs.get_profile().is_ok(),
        cpu_epp: sysfs.get_cpu_epp().is_some(),
        turbo_boost: sysfs.get_turbo_boost().is_some(),
        kbd_brightness: sysfs.get_kbd_brightness().is_ok(),
        charge_limit: sysfs.get_battery_threshold().is_ok(),
        fan_curve_preset: false,
        available_ppt_limits,
        service_running,
    }
}

fn write_pair_via_helper_sync(pair: (String, String)) -> Result<&'static str, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(write_via_helper_async(&[pair], None, true))
        .map(|()| "sysfs (asusius-helper)")
        .map_err(|e| e.to_string())
}

pub(crate) fn set_profile_preferred(
    sysfs: &SysfsBackend,
    profile: Profile,
) -> Result<&'static str, String> {
    if sysfs.is_fake() {
        return sysfs
            .set_profile(profile)
            .map(|()| "sysfs")
            .map_err(|e| e.to_string());
    }
    // Single Tokio runtime for D-Bus (ppd -> asusd) and optional helper fallback.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let dbus_res = rt.block_on(async {
        let tr = tokio::time::timeout(Duration::from_millis(900), ZbusTransport::system())
            .await
            .ok()?
            .ok()?;
        tr.set_profile(profile).await.ok()
    });
    if let Some(backend) = dbus_res {
        if should_persist_hardware_state(sysfs) {
            let _ = commands::send_ipc_sync(
                IpcOp::SetProfile,
                json!({"profile": profile.as_str(), "already_applied": true}),
            );
        }
        return Ok(match backend.as_str() {
            "ppd" => "ppd",
            "asusd" => "asusd (optional)",
            _ => "dbus",
        });
    }
    match sysfs.set_profile(profile) {
        Ok(()) => {
            if should_persist_hardware_state(sysfs) {
                let _ = commands::send_ipc_sync(
                    IpcOp::SetProfile,
                    json!({"profile": profile.as_str(), "already_applied": true}),
                );
            }
            return Ok("sysfs");
        }
        Err(
            asusius_core::AsusiusError::PrivilegeRequired(_)
            | asusius_core::AsusiusError::BackendUnavailable(_),
        ) => {}
        Err(e) => return Err(e.to_string()),
    }
    let pair = sysfs
        .profile_write_pair(profile)
        .map_err(|e| e.to_string())?;
    rt.block_on(write_via_helper_async(&[pair], None, true))
        .map(|()| {
            if should_persist_hardware_state(sysfs) {
                let _ = commands::send_ipc_sync(
                    IpcOp::SetProfile,
                    json!({"profile": profile.as_str(), "already_applied": true}),
                );
            }
            "sysfs (asusius-helper)"
        })
        .map_err(|e| e.to_string())
}

pub(crate) fn set_battery_threshold_preferred(
    sysfs: &SysfsBackend,
    percent: i64,
) -> Result<&'static str, String> {
    asusius_core::validate_charge_limit(percent).map_err(|e| e.to_string())?;
    match sysfs.set_battery_threshold(percent) {
        Ok(()) => return Ok("sysfs"),
        Err(asusius_core::AsusiusError::PrivilegeRequired(_)) if !sysfs.is_fake() => {}
        Err(e) => return Err(e.to_string()),
    }
    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        if let Some(Ok(())) = rt.block_on(async {
            let tr = tokio::time::timeout(Duration::from_millis(900), ZbusTransport::system())
                .await
                .ok()?
                .ok()?;
            if !asusd_is_running(&tr).await {
                return None;
            }
            Some(tr.set_battery_threshold(percent).await)
        }) {
            return Ok("asusd (optional)");
        }
    }
    let pair = sysfs
        .battery_threshold_write_pair(percent)
        .map_err(|e| e.to_string())?;
    write_pair_via_helper_sync(pair)
}

pub fn try_delegate_scenario_ipc(
    sock: &Path,
    op: IpcOp,
    params: Value,
) -> Option<Result<Value, String>> {
    if !sock.exists() {
        return None;
    }
    match commands::send_ipc_sync_to(sock, op, params) {
        Ok(v) => Some(Ok(v)),
        Err(e) if e.starts_with("cannot connect to ") => None,
        Err(e) => Some(Err(e)),
    }
}

#[cfg(test)]
mod redaction_tests {
    use super::*;

    #[test]
    fn redact_json_strings_preserves_structure_and_scrubs_values() {
        let ctx = RedactContext {
            home: Some("/home/alice".into()),
            user: Some("alice".into()),
            hostname: Some("testhost".into()),
            serial_tokens: Vec::new(),
        };
        let mut val = json!({
            "effects_error": "serial=12345 at /home/alice/cfg",
            "nested": ["pci=0000:01:00.0", "host=testhost"]
        });
        redact_json_strings(&mut val, &ctx);
        let eff = val["effects_error"].as_str().unwrap();
        assert!(eff.contains("serial=<redacted>"), "{eff}");
        assert!(!eff.contains("12345"), "{eff}");
        assert!(!eff.contains("alice"), "{eff}");
        assert_eq!(val["nested"][0].as_str().unwrap(), "pci=0000:01:00.0");
        assert_eq!(val["nested"][1].as_str().unwrap(), "host=<hostname>");
    }
}
