// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use asusius_core::{AsusiusError, Result};
use serde::{Deserialize, Serialize};
use zbus::OwnedVariant;

use crate::dbus::{new_shared_bus, SharedBusCell};

pub const SYSTEMD_BUS: &str = "org.freedesktop.systemd1";
pub const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
pub const SYSTEMD_MANAGER_IFACE: &str = "org.freedesktop.systemd1.Manager";
pub const SYSTEMD_UNIT_IFACE: &str = "org.freedesktop.systemd1.Unit";
pub const SYSTEMD_SERVICE_IFACE: &str = "org.freedesktop.systemd1.Service";

pub type ServiceFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const CG_SUFFIXES: [&str; 5] = [".service", ".scope", ".socket", ".mount", ".swap"];
const ACTION_TYPES: [&str; 4] = [".service", ".socket", ".timer", ".path"];

const CRITICAL_PATTERNS: &[&str] = &[
    "dbus.service",
    "dbus.socket",
    "dbus-broker.service",
    "dbus-broker.socket",
    "dbus-*.service",
    "dbus-*.socket",
    "systemd-*",
    "polkit.service",
    "polkitd.service",
    "NetworkManager.service",
    "NetworkManager-*.service",
    "network-manager.service",
    "wpa_supplicant.service",
    "iwd.service",
    "ModemManager.service",
    "thermald.service",
    "acpid.service",
    "auditd.service",
    "display-manager.service",
    "gdm.service",
    "gdm3.service",
    "gdm-*.service",
    "greetd.service",
    "lightdm.service",
    "sddm.service",
    "lxdm.service",
    "user@*.service",
    "user-runtime-dir@*.service",
    "getty@*.service",
    "autovt@*.service",
    "accounts-daemon.service",
    "udisks2.service",
    "upower.service",
    "init.scope",
    "org.gnome.Shell*",
    "gnome-session*",
    "org.gnome.SettingsDaemon.*",
    "xdg-desktop-portal*.service",
    "xdg-desktop-portal*.socket",
    "pipewire*.service",
    "pipewire*.socket",
    "wireplumber.service",
    "at-spi-dbus-bus.service",
    "gnome-keyring-daemon.*",
    "asusd.service",
    "cardwired.service",
    "supergfxd.service",
    "power-profiles-daemon.service",
    "tlp.service",
    "tuned.service",
    "tuned-ppd.service",
    "asusius*",
    "asusiusd*",
    "app-io.github.hamzagouda.Asusius*",
    "apparmor.service",
    "ufw.service",
    "firewalld.service",
    "nftables.service",
    "iptables.service",
    "ssh.service",
    "sshd.service",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceScope {
    System,
    User,
}

impl ServiceScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServiceAction {
    Start,
    Stop,
    Restart,
    Enable,
    Disable,
}

impl ServiceAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Enable => "enable",
            Self::Disable => "disable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceUnit {
    pub name: String,
    pub description: String,
    pub load_state: String,
    pub active_state: String,
    pub sub_state: String,
    pub unit_file_state: String,
    pub unit_type: String,
    pub main_pid: Option<u32>,
    pub memory_bytes: Option<u64>,
    pub tasks_current: Option<u32>,
    pub cgroup_path: Option<String>,
    pub path: String,
    pub object_path: String,
    pub scope: ServiceScope,
    pub core_protected: bool,
}

impl ServiceUnit {
    pub fn state_text(&self) -> String {
        if self.active_state == "failed" {
            return "Failed".into();
        }
        if self.active_state == "active" {
            if self.sub_state == "running" {
                return "Running".into();
            }
            let s = if self.sub_state.is_empty() {
                "active"
            } else {
                &self.sub_state
            };
            let mut ch = s.chars();
            return match ch.next() {
                Some(first) => first.to_uppercase().collect::<String>() + ch.as_str(),
                None => "Active".into(),
            };
        }
        if matches!(
            self.active_state.as_str(),
            "activating" | "deactivating" | "reloading"
        ) {
            let mut ch = self.active_state.chars();
            return match ch.next() {
                Some(first) => first.to_uppercase().collect::<String>() + ch.as_str(),
                None => self.active_state.clone(),
            };
        }
        "Stopped".into()
    }

    pub fn state_tone(&self) -> &'static str {
        match self.active_state.as_str() {
            "failed" => "err",
            "active" => "ok",
            "activating" | "deactivating" | "reloading" => "warn",
            _ => "dim",
        }
    }

    pub fn enabled_text(&self) -> &str {
        match self.unit_file_state.as_str() {
            "enabled" => "Enabled",
            "enabled-runtime" => "Enabled (runtime)",
            "disabled" => "Disabled",
            "static" => "Static",
            "masked" => "Masked",
            "generated" => "Generated",
            "indirect" => "Indirect",
            "alias" => "Alias",
            "linked" => "Linked",
            "transient" => "Transient",
            "" => "–",
            other => other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ServiceDetails {
    pub fragment: Option<String>,
    pub since_us: u64,
    pub triggered_by: Vec<String>,
    pub main_pid: Option<u32>,
}

pub fn valid_unit_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'.' | b'\\' | b'@' | b'-')
        })
}

pub fn unit_type_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, suffix)) => suffix.to_string(),
        None => String::new(),
    }
}

pub fn template_of(name: &str) -> String {
    if let Some(at) = name.find('@') {
        if let Some(dot) = name[at + 1..].rfind('.') {
            let suffix = &name[at + 1 + dot..];
            return format!("{}@{suffix}", &name[..at]);
        }
    }
    name.to_string()
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn is_core_protected_unit(name: &str, path: &str, _scope: ServiceScope) -> bool {
    let mut candidates = vec![name.to_string()];
    if !path.is_empty() {
        if let Some(base) = Path::new(path).file_name().and_then(|n| n.to_str()) {
            if !base.is_empty() && base != name {
                candidates.push(base.to_string());
            }
        }
    }
    for c in &candidates {
        let tmpl = template_of(c);
        for &pat in CRITICAL_PATTERNS {
            if glob_match(pat, c) || glob_match(pat, &tmpl) {
                return true;
            }
        }
    }
    false
}

pub fn refusal_reason(unit: &ServiceUnit, action: ServiceAction) -> Option<String> {
    if !valid_unit_name(&unit.name) {
        return Some("unusual unit name".into());
    }
    if !ACTION_TYPES.iter().any(|suf| unit.name.ends_with(suf)) {
        return Some("only services, sockets, timers and paths can be changed here".into());
    }
    if matches!(
        unit.load_state.as_str(),
        "masked" | "not-found" | "error" | "bad-setting"
    ) {
        return Some(format!("the unit is {}", unit.load_state));
    }
    if matches!(
        action,
        ServiceAction::Stop | ServiceAction::Restart | ServiceAction::Disable
    ) && is_core_protected_unit(&unit.name, &unit.path, unit.scope)
    {
        return Some(
            "a core part of the system or the desktop session; stopping it can log you out or cut connectivity"
                .into(),
        );
    }
    if matches!(action, ServiceAction::Enable | ServiceAction::Disable)
        && !matches!(unit.unit_file_state.as_str(), "enabled" | "disabled")
    {
        return Some(format!(
            "cannot change enabled state for a {} unit",
            if unit.unit_file_state.is_empty() {
                "transient"
            } else {
                &unit.unit_file_state
            }
        ));
    }
    None
}

/// Read `(memory_bytes, first_pid, tasks_current)` from a cgroup directory under `cg_dir`.
pub fn read_cgroup_stats(cg_dir: &Path) -> (Option<u64>, Option<u32>, Option<u32>) {
    let mem = fs::read_to_string(cg_dir.join("memory.current"))
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<u64>().ok());
    let procs_raw = fs::read_to_string(cg_dir.join("cgroup.procs")).ok();
    let mut first_pid: Option<u32> = None;
    let mut count: u32 = 0;
    if let Some(ref raw) = procs_raw {
        for tok in raw.split_whitespace() {
            if let Ok(pid) = tok.parse::<u32>() {
                count = count.saturating_add(1);
                first_pid = Some(match first_pid {
                    Some(prev) => prev.min(pid),
                    None => pid,
                });
            }
        }
    }
    let tasks = fs::read_to_string(cg_dir.join("pids.current"))
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<u32>().ok())
        .or(if procs_raw.is_some() {
            Some(count)
        } else {
            None
        });
    (mem, first_pid, tasks)
}

pub fn cgroup_root_under(sys_root: &Path, scope: ServiceScope, uid: u32) -> PathBuf {
    let base = sys_root.join("sys/fs/cgroup");
    match scope {
        ServiceScope::User => base.join(format!("user.slice/user-{uid}.slice/user@{uid}.service")),
        ServiceScope::System => base,
    }
}

pub fn cgroup_map(root: &Path, max_depth: usize) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if CG_SUFFIXES.iter().any(|s| name.ends_with(s)) {
                out.entry(name.clone()).or_insert_with(|| path.clone());
            }
            if depth < max_depth
                && (depth == 0 || name.ends_with(".slice") || name.ends_with(".service"))
            {
                stack.push((path, depth + 1));
            }
        }
    }
    out
}

pub trait ServicesBackend: Send + Sync {
    fn list_units(
        &self,
        scope: ServiceScope,
        force_files: bool,
    ) -> ServiceFuture<'_, Result<Vec<ServiceUnit>>>;
    fn details<'a>(&'a self, unit: &'a ServiceUnit) -> ServiceFuture<'a, ServiceDetails>;
    fn logs<'a>(&'a self, unit: &'a ServiceUnit, lines: usize)
        -> ServiceFuture<'a, Result<String>>;
    fn act<'a>(
        &'a self,
        unit: &'a ServiceUnit,
        action: ServiceAction,
    ) -> ServiceFuture<'a, Result<String>>;
}

pub async fn fetch_unit_journal_logs(
    scope: ServiceScope,
    unit_name: &str,
    lines: usize,
) -> Result<String> {
    if !valid_unit_name(unit_name) {
        return Err(AsusiusError::Validation(format!(
            "invalid systemd unit name: {unit_name:?}"
        )));
    }
    let count = lines.clamp(1, 200).to_string();
    let mut cmd = tokio::process::Command::new("journalctl");
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("--no-pager")
        .arg("--output=short-iso")
        .arg("-n")
        .arg(&count);
    if scope == ServiceScope::User {
        cmd.arg("--user");
    }
    cmd.arg("-u").arg(unit_name);

    let out = tokio::time::timeout(Duration::from_millis(2500), cmd.output())
        .await
        .map_err(|_| AsusiusError::Backend("journalctl timed out after 2.5s".into()))?
        .map_err(|e| AsusiusError::Backend(format!("journalctl launch failed: {e}")))?;

    let mut raw = String::from_utf8_lossy(&out.stdout).into_owned();
    if raw.trim().is_empty() && !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !err.is_empty() {
            return Err(AsusiusError::Backend(err));
        }
    }
    const MAX_BYTES: usize = 64 * 1024;
    if raw.len() > MAX_BYTES {
        let mut end = MAX_BYTES;
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        raw.truncate(end);
        raw.push_str("\n… [truncated]");
    }
    if raw.trim().is_empty() {
        Ok("(No recent journal entries)".into())
    } else {
        Ok(raw)
    }
}

type UnitFilesMap = BTreeMap<String, (String, String)>;

pub struct SystemdDbusServices {
    cg_sys_root: PathBuf,
    files_cache: Mutex<BTreeMap<ServiceScope, UnitFilesMap>>,
    refresh_n: Mutex<u64>,
    sys_conn: SharedBusCell,
    user_conn: SharedBusCell,
}

async fn systemd_proxy<'a>(
    conn: &'a zbus::Connection,
    path: &'a str,
    iface: &'a str,
) -> Result<zbus::Proxy<'a>> {
    zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
        .destination(SYSTEMD_BUS)
        .path(path)
        .interface(iface)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|e| AsusiusError::Backend(e.to_string()))
}

impl Default for SystemdDbusServices {
    fn default() -> Self {
        Self::with_sysfs_root(PathBuf::from("/"))
    }
}

impl SystemdDbusServices {
    pub fn with_sysfs_root(sys_root: PathBuf) -> Self {
        Self::with_shared_buses(sys_root, new_shared_bus(), new_shared_bus())
    }

    pub fn with_shared_buses(
        sys_root: PathBuf,
        sys_conn: SharedBusCell,
        user_conn: SharedBusCell,
    ) -> Self {
        Self {
            cg_sys_root: sys_root,
            files_cache: Mutex::new(BTreeMap::new()),
            refresh_n: Mutex::new(0),
            sys_conn,
            user_conn,
        }
    }

    async fn connect(&self, scope: ServiceScope) -> Result<&zbus::Connection> {
        let cell = match scope {
            ServiceScope::System => &self.sys_conn,
            ServiceScope::User => &self.user_conn,
        };
        cell.get_or_try_init(|| async move {
            match scope {
                ServiceScope::System => zbus::Connection::system().await,
                ServiceScope::User => zbus::Connection::session().await,
            }
            .map_err(|e| AsusiusError::BackendUnavailable(format!("systemd bus unavailable: {e}")))
        })
        .await
    }

    async fn fetch_unit_files(conn: &zbus::Connection) -> Result<UnitFilesMap> {
        let proxy = systemd_proxy(conn, SYSTEMD_PATH, SYSTEMD_MANAGER_IFACE).await?;
        let rows: Vec<(String, String)> = proxy
            .call("ListUnitFiles", &())
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
        let mut map = BTreeMap::new();
        for (path, st) in rows {
            if let Some(base) = Path::new(&path).file_name().and_then(|n| n.to_str()) {
                map.insert(base.to_string(), (st, path));
            }
        }
        Ok(map)
    }
}

type RawUnitTuple = (
    String,
    String,
    String,
    String,
    String,
    String,
    zbus::OwnedObjectPath,
    u32,
    String,
    zbus::OwnedObjectPath,
);

impl ServicesBackend for SystemdDbusServices {
    fn list_units(
        &self,
        scope: ServiceScope,
        force_files: bool,
    ) -> ServiceFuture<'_, Result<Vec<ServiceUnit>>> {
        Box::pin(async move {
            let conn = self.connect(scope).await?;
            let proxy = systemd_proxy(conn, SYSTEMD_PATH, SYSTEMD_MANAGER_IFACE).await?;
            let rows: Vec<RawUnitTuple> = proxy
                .call("ListUnits", &())
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;

            let need_files = {
                let mut n = self
                    .refresh_n
                    .lock()
                    .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
                let cur = *n;
                *n = n.saturating_add(1);
                let empty = self
                    .files_cache
                    .lock()
                    .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                    .get(&scope)
                    .map(BTreeMap::is_empty)
                    .unwrap_or(true);
                force_files || empty || cur.is_multiple_of(10)
            };
            if need_files {
                if let Ok(files) = Self::fetch_unit_files(conn).await {
                    if let Ok(mut guard) = self.files_cache.lock() {
                        guard.insert(scope, files);
                    }
                }
            }
            let files = self
                .files_cache
                .lock()
                .ok()
                .and_then(|g| g.get(&scope).cloned())
                .unwrap_or_default();

            let uid = rustix::process::getuid().as_raw();
            let cg_sys_root = self.cg_sys_root.clone();
            let out = tokio::task::spawn_blocking(move || {
                let cg_root = cgroup_root_under(&cg_sys_root, scope, uid);
                let cg = cgroup_map(&cg_root, 4);
                let cg_base = cg_sys_root.join("sys/fs/cgroup");

                let mut seen = BTreeSet::new();
                let mut out = Vec::with_capacity(rows.len() + files.len());
                for (name, desc, load, active, sub, _follow, opath, _, _, _) in rows {
                    seen.insert(name.clone());
                    let tmpl = template_of(&name);
                    let (file_state, path) = files
                        .get(&name)
                        .or_else(|| files.get(&tmpl))
                        .cloned()
                        .unwrap_or_default();
                    let cg_dir = cg.get(&name);
                    let (mem, pid, tasks) = if active == "active" {
                        cg_dir
                            .map(|d| read_cgroup_stats(d))
                            .unwrap_or((None, None, None))
                    } else {
                        (None, None, None)
                    };
                    let cgroup_rel = cg_dir.and_then(|d| {
                        d.strip_prefix(&cg_base)
                            .ok()
                            .map(|p| format!("/{}", p.to_string_lossy()))
                    });
                    let protected = is_core_protected_unit(&name, &path, scope);
                    out.push(ServiceUnit {
                        unit_type: unit_type_of(&name),
                        name,
                        description: desc,
                        load_state: load,
                        active_state: active,
                        sub_state: sub,
                        unit_file_state: file_state,
                        main_pid: pid,
                        memory_bytes: mem,
                        tasks_current: tasks,
                        cgroup_path: cgroup_rel,
                        path,
                        object_path: opath.as_str().to_string(),
                        scope,
                        core_protected: protected,
                    });
                }
                for (name, (st, fpath)) in files {
                    if seen.contains(&name) || name.contains("@.") {
                        continue;
                    }
                    let load = if st == "masked" { "masked" } else { "unloaded" };
                    let protected = is_core_protected_unit(&name, &fpath, scope);
                    out.push(ServiceUnit {
                        unit_type: unit_type_of(&name),
                        name,
                        description: String::new(),
                        load_state: load.into(),
                        active_state: "inactive".into(),
                        sub_state: "dead".into(),
                        unit_file_state: st,
                        main_pid: None,
                        memory_bytes: None,
                        tasks_current: None,
                        cgroup_path: None,
                        path: fpath,
                        object_path: String::new(),
                        scope,
                        core_protected: protected,
                    });
                }
                out
            })
            .await
            .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            Ok(out)
        })
    }

    fn details<'a>(&'a self, unit: &'a ServiceUnit) -> ServiceFuture<'a, ServiceDetails> {
        Box::pin(async move {
            let mut details = ServiceDetails {
                fragment: if unit.path.is_empty() {
                    None
                } else {
                    Some(unit.path.clone())
                },
                ..Default::default()
            };
            if unit.object_path.is_empty() {
                return details;
            }
            let Ok(conn) = self.connect(unit.scope).await else {
                return details;
            };
            if let Ok(prop_proxy) = systemd_proxy(
                conn,
                unit.object_path.as_str(),
                "org.freedesktop.DBus.Properties",
            )
            .await
            {
                if let Ok(props) = prop_proxy
                    .call::<_, _, HashMap<String, OwnedVariant>>("GetAll", &(SYSTEMD_UNIT_IFACE,))
                    .await
                {
                    if let Some(frag) = props
                        .get("FragmentPath")
                        .and_then(|v| String::try_from(v.clone()).ok())
                        .filter(|s| !s.is_empty())
                    {
                        details.fragment = Some(frag);
                    }
                    if let Some(ts) = props
                        .get("ActiveEnterTimestamp")
                        .and_then(|v| u64::try_from(v.clone()).ok())
                    {
                        details.since_us = ts;
                    }
                    if let Some(trig) = props
                        .get("TriggeredBy")
                        .and_then(|v| Vec::<String>::try_from(v.clone()).ok())
                    {
                        details.triggered_by = trig;
                    }
                }
                if unit.name.ends_with(".service") {
                    if let Ok(val) = prop_proxy
                        .call::<_, _, OwnedVariant>("Get", &(SYSTEMD_SERVICE_IFACE, "MainPID"))
                        .await
                    {
                        if let Ok(pid) = u32::try_from(val) {
                            details.main_pid = if pid > 0 { Some(pid) } else { None };
                        }
                    }
                }
            }
            details
        })
    }

    fn act<'a>(
        &'a self,
        unit: &'a ServiceUnit,
        action: ServiceAction,
    ) -> ServiceFuture<'a, Result<String>> {
        Box::pin(async move {
            if let Some(why) = refusal_reason(unit, action) {
                return Err(AsusiusError::Validation(format!("{}: {why}", unit.name)));
            }
            let conn = self.connect(unit.scope).await?;
            let method = match action {
                ServiceAction::Start => "StartUnit",
                ServiceAction::Stop => "StopUnit",
                ServiceAction::Restart => "RestartUnit",
                ServiceAction::Enable => "EnableUnitFiles",
                ServiceAction::Disable => "DisableUnitFiles",
            };
            let interactive = unit.scope == ServiceScope::System;
            let proxy = systemd_proxy(conn, SYSTEMD_PATH, SYSTEMD_MANAGER_IFACE).await?;
            let flags: zbus::proxy::MethodFlags = if interactive {
                zbus::proxy::MethodFlags::ALLOW_INTERACTIVE_AUTH
            } else {
                zbus::proxy::MethodFlags::empty()
            };
            match action {
                ServiceAction::Start | ServiceAction::Stop | ServiceAction::Restart => {
                    proxy
                        .call_with_flags::<_, _, zbus::OwnedObjectPath>(
                            method,
                            flags,
                            &(unit.name.as_str(), "replace"),
                        )
                        .await
                        .map(|_| ())
                        .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                }
                ServiceAction::Enable => {
                    proxy
                        .call_with_flags::<_, _, (bool, Vec<(String, String, String)>)>(
                            method,
                            flags,
                            &(vec![unit.name.as_str()], false, false),
                        )
                        .await
                        .map(|_| ())
                        .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                }
                ServiceAction::Disable => {
                    proxy
                        .call_with_flags::<_, _, Vec<(String, String, String)>>(
                            method,
                            flags,
                            &(vec![unit.name.as_str()], false),
                        )
                        .await
                        .map(|_| ())
                        .map_err(|e| AsusiusError::Backend(e.to_string()))?;
                }
            }
            if let Ok(mut guard) = self.files_cache.lock() {
                guard.remove(&unit.scope);
            }
            Ok(format!("{} {}", action.as_str(), unit.name))
        })
    }

    fn logs<'a>(
        &'a self,
        unit: &'a ServiceUnit,
        lines: usize,
    ) -> ServiceFuture<'a, Result<String>> {
        Box::pin(fetch_unit_journal_logs(unit.scope, &unit.name, lines))
    }
}

use std::collections::HashMap;

#[derive(Debug)]
pub struct FakeServicesBackend {
    pub units: Mutex<Vec<ServiceUnit>>,
    pub action_log: Mutex<Vec<(ServiceScope, ServiceAction, String)>>,
}

impl Default for FakeServicesBackend {
    fn default() -> Self {
        let mk = |name: &str,
                  desc: &str,
                  active: &str,
                  sub: &str,
                  fstate: &str,
                  pid: Option<u32>,
                  mem: Option<u64>,
                  scope: ServiceScope| ServiceUnit {
            unit_type: unit_type_of(name),
            core_protected: is_core_protected_unit(name, "", scope),
            name: name.into(),
            description: desc.into(),
            load_state: "loaded".into(),
            active_state: active.into(),
            sub_state: sub.into(),
            unit_file_state: fstate.into(),
            main_pid: pid,
            memory_bytes: mem,
            tasks_current: pid.map(|_| 1),
            cgroup_path: None,
            path: format!("/usr/lib/systemd/{}/{name}", scope.as_str()),
            object_path: String::new(),
            scope,
        };
        let sys = vec![
            mk(
                "NetworkManager.service",
                "Network Manager",
                "active",
                "running",
                "enabled",
                Some(1243),
                Some(10_625_024),
                ServiceScope::System,
            ),
            mk(
                "asusd.service",
                "ASUS Notebook Control",
                "active",
                "running",
                "enabled",
                Some(1408),
                Some(6_291_456),
                ServiceScope::System,
            ),
            mk(
                "bluetooth.service",
                "Bluetooth service",
                "active",
                "running",
                "enabled",
                Some(1201),
                Some(3_145_728),
                ServiceScope::System,
            ),
            mk(
                "cups.service",
                "CUPS Scheduler",
                "active",
                "running",
                "enabled",
                Some(1650),
                Some(9_437_184),
                ServiceScope::System,
            ),
            mk(
                "docker.service",
                "Docker Application Container Engine",
                "inactive",
                "dead",
                "disabled",
                None,
                None,
                ServiceScope::System,
            ),
            mk(
                "gdm.service",
                "GNOME Display Manager",
                "active",
                "running",
                "static",
                Some(1525),
                Some(5_242_880),
                ServiceScope::System,
            ),
            mk(
                "thermald.service",
                "Thermal Daemon Service",
                "failed",
                "failed",
                "enabled",
                None,
                None,
                ServiceScope::System,
            ),
            mk(
                "asusiusd.service",
                "Asusius automation daemon",
                "active",
                "running",
                "enabled",
                Some(1880),
                Some(8_192_000),
                ServiceScope::User,
            ),
            mk(
                "gnome-keyring-daemon.service",
                "GNOME Keyring",
                "active",
                "running",
                "static",
                Some(1410),
                Some(4_194_304),
                ServiceScope::User,
            ),
            mk(
                "my-custom.service",
                "Custom background sync",
                "inactive",
                "dead",
                "disabled",
                None,
                None,
                ServiceScope::User,
            ),
        ];
        Self {
            units: Mutex::new(sys),
            action_log: Mutex::new(Vec::new()),
        }
    }
}

impl ServicesBackend for FakeServicesBackend {
    fn list_units(
        &self,
        scope: ServiceScope,
        _force_files: bool,
    ) -> ServiceFuture<'_, Result<Vec<ServiceUnit>>> {
        Box::pin(async move {
            let guard = self
                .units
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            Ok(guard.iter().filter(|u| u.scope == scope).cloned().collect())
        })
    }

    fn details<'a>(&'a self, unit: &'a ServiceUnit) -> ServiceFuture<'a, ServiceDetails> {
        Box::pin(async move {
            ServiceDetails {
                fragment: if unit.path.is_empty() {
                    None
                } else {
                    Some(unit.path.clone())
                },
                since_us: 1_700_000_000_000_000,
                triggered_by: Vec::new(),
                main_pid: unit.main_pid,
            }
        })
    }

    fn act<'a>(
        &'a self,
        unit: &'a ServiceUnit,
        action: ServiceAction,
    ) -> ServiceFuture<'a, Result<String>> {
        Box::pin(async move {
            if let Some(why) = refusal_reason(unit, action) {
                return Err(AsusiusError::Validation(format!("{}: {why}", unit.name)));
            }
            let mut units = self
                .units
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            if let Some(u) = units
                .iter_mut()
                .find(|u| u.name == unit.name && u.scope == unit.scope)
            {
                match action {
                    ServiceAction::Start | ServiceAction::Restart => {
                        u.active_state = "active".into();
                        u.sub_state = "running".into();
                        if u.main_pid.is_none() {
                            u.main_pid = Some(9999);
                        }
                    }
                    ServiceAction::Stop => {
                        u.active_state = "inactive".into();
                        u.sub_state = "dead".into();
                        u.main_pid = None;
                        u.memory_bytes = None;
                    }
                    ServiceAction::Enable => {
                        u.unit_file_state = "enabled".into();
                    }
                    ServiceAction::Disable => {
                        u.unit_file_state = "disabled".into();
                    }
                }
            }
            self.action_log
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .push((unit.scope, action, unit.name.clone()));
            Ok(format!("{} {}", action.as_str(), unit.name))
        })
    }

    fn logs<'a>(
        &'a self,
        unit: &'a ServiceUnit,
        lines: usize,
    ) -> ServiceFuture<'a, Result<String>> {
        Box::pin(async move {
            if !valid_unit_name(&unit.name) {
                return Err(AsusiusError::Validation(format!(
                    "invalid systemd unit name: {:?}",
                    unit.name
                )));
            }
            let n = lines.clamp(1, 200);
            let mut out = vec![
                format!(
                    "2026-12-13T11:00:01+0200 tuf-f16 systemd[1]: Started {} ({}).",
                    unit.name,
                    unit.scope.as_str()
                ),
                format!(
                    "2026-12-13T11:00:02+0200 tuf-f16 {}[{}]: Ready ({}, {}; tail {n}).",
                    unit.name.trim_end_matches(".service"),
                    unit.main_pid.unwrap_or(1000),
                    unit.active_state,
                    unit.sub_state,
                ),
            ];
            if unit.active_state == "failed" {
                out.push(format!(
                    "2026-12-13T11:00:03+0200 tuf-f16 systemd[1]: {}: Main process exited with failure status.",
                    unit.name
                ));
            }
            Ok(out.join("\n"))
        })
    }
}

#[cfg(test)]
mod w4_log_tests {
    use super::*;

    #[tokio::test]
    async fn fake_backend_returns_deterministic_logs_and_rejects_bad_unit_names() {
        let fake = FakeServicesBackend::default();
        let unit = fake
            .list_units(ServiceScope::User, false)
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        let text = fake.logs(&unit, 50).await.unwrap();
        assert!(text.contains(&unit.name));

        let err = fetch_unit_journal_logs(ServiceScope::User, "../bad;rm", 10).await;
        assert!(err.is_err());
    }
}
