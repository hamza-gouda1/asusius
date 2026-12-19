// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PidStat {
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    pub utime: u64,
    pub stime: u64,
    pub threads: u32,
    pub starttime: u64,
    pub rss_pages: u64,
    pub nice: i32,
}

/// Parse `/proc/<pid>/stat` safely even when `comm` contains spaces or `)`.
pub fn parse_pid_stat(data: &[u8]) -> Option<PidStat> {
    let left = data.iter().position(|&b| b == b'(')?;
    let right = data.iter().rposition(|&b| b == b')')?;
    if left >= right {
        return None;
    }
    let comm = String::from_utf8_lossy(&data[left + 1..right]).into_owned();
    let tail = std::str::from_utf8(data.get(right + 2..)?).ok()?;
    let f: Vec<&str> = tail.split_whitespace().collect();
    if f.len() < 22 {
        return None;
    }
    Some(PidStat {
        comm,
        state: f[0].chars().next()?,
        ppid: f[1].parse().ok()?,
        utime: f[11].parse().ok()?,
        stime: f[12].parse().ok()?,
        nice: f[16].parse().ok()?,
        threads: f[17].parse().ok()?,
        starttime: f[19].parse().ok()?,
        rss_pages: f[21].parse().ok()?,
    })
}

pub fn parse_statm(data: &[u8], page_size: u64) -> Option<(u64, u64)> {
    let text = std::str::from_utf8(data).ok()?;
    let mut parts = text.split_whitespace();
    let _size = parts.next()?;
    let resident: u64 = parts.next()?.parse().ok()?;
    let shared: u64 = parts.next()?.parse().ok()?;
    let private_pages = resident.saturating_sub(shared);
    Some((
        private_pages.saturating_mul(page_size),
        shared.saturating_mul(page_size),
    ))
}

pub fn parse_io(data: &[u8]) -> Option<(u64, u64)> {
    let text = std::str::from_utf8(data).ok()?;
    let mut r = None;
    let mut w = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("read_bytes:") {
            r = Some(rest.trim().parse::<u64>().ok()?);
        } else if let Some(rest) = line.strip_prefix("write_bytes:") {
            w = Some(rest.trim().parse::<u64>().ok()?);
        }
    }
    Some((r?, w?))
}

pub fn parse_vmswap(data: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(data).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmSwap:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb * 1024);
        }
    }
    None
}

pub fn parse_vmhwm(data: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(data).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb * 1024);
        }
    }
    None
}

pub fn parse_uid(data: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(data).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

pub fn unescape_unit(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 3 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'x' {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 2..i + 4]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn app_from_cgroup(text: &str) -> (Option<String>, Option<String>) {
    let line = text
        .lines()
        .find(|l| l.starts_with("0::"))
        .map(|l| &l[3..])
        .or_else(|| text.lines().next().and_then(|l| l.splitn(3, ':').nth(2)))
        .unwrap_or("");
    let parts: Vec<&str> = line.split('/').filter(|p| !p.is_empty()).collect();
    let unit = parts.last().map(|s| (*s).to_string());
    for p in parts.iter().rev() {
        if p.starts_with("app-") {
            if let Some(app) = extract_xdg_app_id(p) {
                return (Some(unescape_unit(app)), unit);
            }
        }
        if let Some(rest) = p.strip_prefix("snap.") {
            if let Some(snap_name) = rest.split('.').next() {
                return (Some(format!("snap.{snap_name}")), unit);
            }
        }
    }
    (None, unit)
}

fn extract_xdg_app_id(unit_name: &str) -> Option<&str> {
    let mut s = unit_name.strip_prefix("app-")?;
    for prefix in ["gnome-", "kde-", "flatpak-", "snap-", "xfce-"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    if let Some(rest) = s.strip_prefix("dbus-:") {
        if let Some(idx) = rest.find('-') {
            s = &rest[idx + 1..];
        }
    }
    let body = s
        .strip_suffix(".scope")
        .or_else(|| s.strip_suffix(".service"))
        .or_else(|| s.strip_suffix(".slice"))
        .unwrap_or(s);
    if let Some(idx) = body.rfind('-') {
        let tail = &body[idx + 1..];
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            return Some(&body[..idx]);
        }
    }
    if let Some(idx) = body.find('@') {
        return Some(&body[..idx]);
    }
    Some(body)
}

/// Recover full process name when `/proc/<pid>/stat` `comm` is truncated to 15 chars.
pub fn recover_full_proc_name(comm: &str, argv0: Option<&str>) -> String {
    if comm.len() >= 15 {
        if let Some(a0) = argv0 {
            let base = a0.rsplit('/').next().unwrap_or(a0).trim();
            if !base.is_empty() && base.starts_with(comm) {
                return base.to_string();
            }
        }
    }
    comm.to_string()
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ProcEntry {
    pub pid: u32,
    pub ppid: u32,
    pub start: u64,
    pub name: String,
    pub cmdline: String,
    pub uid: Option<u32>,
    pub state: char,
    pub threads: u32,
    pub cpu_pct: f64,
    pub rss_bytes: u64,
    #[serde(default)]
    pub private_bytes: u64,
    #[serde(default)]
    pub shared_bytes: u64,
    pub swap_bytes: Option<u64>,
    pub io_read_bytes: Option<u64>,
    pub io_write_bytes: Option<u64>,
    #[serde(default)]
    pub io_read_bps: Option<f64>,
    #[serde(default)]
    pub io_write_bps: Option<f64>,
    #[serde(default)]
    pub gpu_util_pct: Option<f64>,
    #[serde(default)]
    pub gpu_mem_bytes: Option<u64>,
    #[serde(default)]
    pub nice: i32,
    pub app: Option<String>,
    pub unit: Option<String>,
    pub kthread: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessDetails {
    pub pid: u32,
    pub start: u64,
    pub alive: bool,
    pub reused: bool,
    pub name: String,
    pub username: String,
    pub state: char,
    pub threads: u32,
    pub nice: i32,
    pub uptime_s: f64,
    pub cmdline_args: Vec<String>,
    pub cgroup: Option<String>,
    pub vm_hwm_bytes: Option<u64>,
    pub private_bytes: u64,
    pub shared_bytes: u64,
    pub rss_bytes: u64,
    pub swap_bytes: Option<u64>,
}

pub fn lookup_username(root: &Path, uid: u32) -> String {
    if let Ok(passwd) = fs::read_to_string(root.join("etc/passwd")) {
        for line in passwd.lines() {
            let mut cols = line.split(':');
            if let (Some(name), Some(_), Some(uid_s)) = (cols.next(), cols.next(), cols.next()) {
                if uid_s.parse::<u32>().ok() == Some(uid) {
                    return name.to_string();
                }
            }
        }
    }
    uid.to_string()
}

pub fn inspect_process(root: &Path, pid: u32, expected_start: Option<u64>) -> ProcessDetails {
    let page_size = (rustix::param::page_size() as u64).max(4096);
    let clk_tck = (rustix::param::clock_ticks_per_second() as f64).max(1.0);
    let pdir = root.join(format!("proc/{pid}"));
    let Ok(stat_bytes) = fs::read(pdir.join("stat")) else {
        return ProcessDetails {
            pid,
            start: expected_start.unwrap_or(0),
            alive: false,
            reused: false,
            name: format!("pid {pid}"),
            username: "unknown".into(),
            state: 'Z',
            threads: 0,
            nice: 0,
            uptime_s: 0.0,
            cmdline_args: Vec::new(),
            cgroup: None,
            vm_hwm_bytes: None,
            private_bytes: 0,
            shared_bytes: 0,
            rss_bytes: 0,
            swap_bytes: None,
        };
    };
    let Some(st) = parse_pid_stat(&stat_bytes) else {
        return ProcessDetails {
            pid,
            start: expected_start.unwrap_or(0),
            alive: false,
            reused: false,
            name: format!("pid {pid}"),
            username: "unknown".into(),
            state: '?',
            threads: 0,
            nice: 0,
            uptime_s: 0.0,
            cmdline_args: Vec::new(),
            cgroup: None,
            vm_hwm_bytes: None,
            private_bytes: 0,
            shared_bytes: 0,
            rss_bytes: 0,
            swap_bytes: None,
        };
    };
    let reused = expected_start.is_some_and(|exp| exp != st.starttime);
    let status_bytes = fs::read(pdir.join("status")).ok();
    let uid = status_bytes.as_deref().and_then(parse_uid);
    let username = uid
        .map(|u| lookup_username(root, u))
        .unwrap_or_else(|| "–".into());
    let swap_bytes = status_bytes.as_deref().and_then(parse_vmswap);
    let vm_hwm_bytes = status_bytes.as_deref().and_then(parse_vmhwm);

    let cmd_bytes = fs::read(pdir.join("cmdline")).unwrap_or_default();
    let cmdline_args: Vec<String> = cmd_bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    let name = recover_full_proc_name(&st.comm, cmdline_args.first().map(String::as_str));

    let rss_bytes = st.rss_pages.saturating_mul(page_size);
    let (private_bytes, shared_bytes) = fs::read(pdir.join("statm"))
        .ok()
        .and_then(|b| parse_statm(&b, page_size))
        .unwrap_or((rss_bytes, 0));

    let sys_uptime = fs::read_to_string(root.join("proc/uptime"))
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0);
    let proc_start_s = (st.starttime as f64) / clk_tck;
    let uptime_s = (sys_uptime - proc_start_s).max(0.0);

    let cgroup = fs::read_to_string(pdir.join("cgroup"))
        .ok()
        .map(|c| c.trim().to_string());

    ProcessDetails {
        pid,
        start: st.starttime,
        alive: !reused,
        reused,
        name,
        username,
        state: st.state,
        threads: st.threads,
        nice: st.nice,
        uptime_s,
        cmdline_args,
        cgroup,
        vm_hwm_bytes,
        private_bytes,
        shared_bytes,
        rss_bytes,
        swap_bytes,
    }
}

pub fn verify_process_ownership_and_start(
    root: &Path,
    pid: u32,
    expected_start: Option<u64>,
    self_pid: u32,
    own_uid: u32,
) -> Result<(), String> {
    if pid <= 1 {
        return Err("Refusing to signal kernel init / PID 0".into());
    }
    if pid == self_pid {
        return Err("Refusing to signal Asusius itself".into());
    }
    let pdir = root.join(format!("proc/{pid}"));
    let stat_bytes =
        fs::read(pdir.join("stat")).map_err(|_| format!("Process {pid} no longer exists"))?;
    let st =
        parse_pid_stat(&stat_bytes).ok_or_else(|| format!("Process {pid} state unreadable"))?;
    if let Some(exp) = expected_start {
        if st.starttime != exp {
            return Err(format!(
                "PID {pid} was reused by another process; action aborted"
            ));
        }
    }
    let status_bytes =
        fs::read(pdir.join("status")).map_err(|_| format!("Process {pid} status unreadable"))?;
    let proc_uid =
        parse_uid(&status_bytes).ok_or_else(|| format!("Process {pid} owner unknown"))?;
    if proc_uid != own_uid {
        return Err(format!(
            "Process {pid} belongs to UID {proc_uid}, not your user (UID {own_uid})"
        ));
    }
    Ok(())
}

pub fn signal_process_safe(
    root: &Path,
    pid: u32,
    expected_start: Option<u64>,
    force_kill: bool,
    is_fake: bool,
) -> Result<String, String> {
    let own_uid = rustix::process::getuid().as_raw();
    verify_process_ownership_and_start(root, pid, expected_start, std::process::id(), own_uid)?;
    let sig_name = if force_kill { "SIGKILL" } else { "SIGTERM" };
    if is_fake {
        return Ok(format!("Simulated {sig_name} for PID {pid} (fake mode)"));
    }
    let target =
        rustix::process::Pid::from_raw(pid as i32).ok_or_else(|| "Invalid PID".to_string())?;
    let sig = if force_kill {
        rustix::process::Signal::KILL
    } else {
        rustix::process::Signal::TERM
    };
    rustix::process::kill_process(target, sig)
        .map(|()| format!("Sent {sig_name} to PID {pid}"))
        .map_err(|e| format!("Failed to signal PID {pid}: {e}"))
}

pub fn set_process_priority_safe(
    root: &Path,
    pid: u32,
    expected_start: Option<u64>,
    nice: i32,
    is_fake: bool,
) -> Result<String, String> {
    let clamped = nice.clamp(-20, 19);
    let own_uid = rustix::process::getuid().as_raw();
    verify_process_ownership_and_start(root, pid, expected_start, std::process::id(), own_uid)?;
    if is_fake {
        return Ok(format!(
            "Simulated nice={clamped} for PID {pid} (fake mode)"
        ));
    }
    let out = std::process::Command::new("renice")
        .args(["-n", &clamped.to_string(), "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("renice failed: {e}"))?;
    if out.status.success() {
        Ok(format!("Priority for PID {pid} set to {clamped}"))
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("renice exited {}", out.status)
        } else {
            err
        })
    }
}

#[derive(Debug, Clone)]
struct CachedMeta {
    start: u64,
    name: String,
    cmdline: String,
    uid: Option<u32>,
    app: Option<String>,
    unit: Option<String>,
    kthread: bool,
}

#[derive(Debug, Clone)]
struct PrevSample {
    start: u64,
    ticks: u64,
    io_r: Option<u64>,
    io_w: Option<u64>,
    ts: f64,
}

#[derive(Debug, Default)]
pub struct ProcessWalker {
    meta_cache: HashMap<u32, CachedMeta>,
    prev_ticks: HashMap<u32, PrevSample>,
    page_size: u64,
    clk_tck: f64,
    num_cpus: f64,
}

impl ProcessWalker {
    pub fn new() -> Self {
        let page_size = rustix::param::page_size() as u64;
        let clk_tck = rustix::param::clock_ticks_per_second() as f64;
        let num_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1) as f64;
        Self {
            meta_cache: HashMap::new(),
            prev_ticks: HashMap::new(),
            page_size: page_size.max(4096),
            clk_tck: clk_tck.max(1.0),
            num_cpus: num_cpus.max(1.0),
        }
    }

    pub fn with_num_cpus(mut self, cpus: usize) -> Self {
        self.num_cpus = cpus.max(1) as f64;
        self
    }

    pub fn clear(&mut self) {
        self.meta_cache = HashMap::new();
        self.prev_ticks = HashMap::new();
    }

    /// Walk `/proc` (or `<root>/proc`) sequentially to avoid global thread-pool arenas.
    pub fn walk(&mut self, root: &Path, now_s: f64) -> Vec<ProcEntry> {
        let proc_dir = root.join("proc");
        let pids: Vec<u32> = fs::read_dir(&proc_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let s = e.file_name().into_string().ok()?;
                if s.bytes().all(|b| b.is_ascii_digit()) {
                    s.parse::<u32>().ok()
                } else {
                    None
                }
            })
            .collect();

        let page_size = self.page_size;
        let clk_tck = self.clk_tck;
        let num_cpus = self.num_cpus;
        let meta_ref = &self.meta_cache;
        let prev_ref = &self.prev_ticks;

        let raw: Vec<(ProcEntry, u64, CachedMeta)> = pids
            .into_iter()
            .filter_map(|pid| {
                let pdir = proc_dir.join(pid.to_string());
                let stat_bytes = fs::read(pdir.join("stat")).ok()?;
                let st = parse_pid_stat(&stat_bytes)?;
                let ticks = st.utime.saturating_add(st.stime);

                let status_bytes = fs::read(pdir.join("status")).ok();
                let swap_bytes = status_bytes.as_deref().and_then(parse_vmswap);

                let meta = if let Some(cached) =
                    meta_ref.get(&pid).filter(|m| m.start == st.starttime)
                {
                    cached.clone()
                } else {
                    let cmd_bytes = fs::read(pdir.join("cmdline")).unwrap_or_default();
                    let kthread = cmd_bytes.is_empty() || st.ppid == 2 || pid == 2;
                    let args: Vec<String> = cmd_bytes
                        .split(|&b| b == 0)
                        .filter(|s| !s.is_empty())
                        .map(|s| String::from_utf8_lossy(s).into_owned())
                        .collect();
                    let cmdline = if args.is_empty() {
                        format!("[{}]", st.comm)
                    } else {
                        args.join(" ")
                    };
                    let name = recover_full_proc_name(&st.comm, args.first().map(String::as_str));
                    let uid = status_bytes.as_deref().and_then(parse_uid);
                    let (app, unit) = fs::read_to_string(pdir.join("cgroup"))
                        .ok()
                        .map(|c| app_from_cgroup(&c))
                        .unwrap_or((None, None));
                    CachedMeta {
                        start: st.starttime,
                        name,
                        cmdline,
                        uid,
                        app,
                        unit,
                        kthread,
                    }
                };

                let io = fs::read(pdir.join("io")).ok().and_then(|b| parse_io(&b));
                let rss_bytes = st.rss_pages.saturating_mul(page_size);
                let (private_bytes, shared_bytes) = fs::read(pdir.join("statm"))
                    .ok()
                    .and_then(|b| parse_statm(&b, page_size))
                    .unwrap_or((rss_bytes, 0));

                let (cpu_pct, io_read_bps, io_write_bps) = prev_ref
                    .get(&pid)
                    .filter(|p| p.start == st.starttime && now_s > p.ts)
                    .map(|p| {
                        let dt = now_s - p.ts;
                        let dticks = ticks.saturating_sub(p.ticks) as f64;
                        let cpu =
                            ((((dticks / clk_tck) / dt) / num_cpus) * 100.0).clamp(0.0, 100.0);
                        let rbps = match (io.map(|x| x.0), p.io_r) {
                            (Some(cur), Some(prev)) if cur >= prev => {
                                Some((cur - prev) as f64 / dt)
                            }
                            _ => None,
                        };
                        let wbps = match (io.map(|x| x.1), p.io_w) {
                            (Some(cur), Some(prev)) if cur >= prev => {
                                Some((cur - prev) as f64 / dt)
                            }
                            _ => None,
                        };
                        (cpu, rbps, wbps)
                    })
                    .unwrap_or((0.0, None, None));

                let entry = ProcEntry {
                    pid,
                    ppid: st.ppid,
                    start: st.starttime,
                    name: meta.name.clone(),
                    cmdline: meta.cmdline.clone(),
                    uid: meta.uid,
                    state: st.state,
                    threads: st.threads,
                    cpu_pct: (cpu_pct * 10.0).round() / 10.0,
                    rss_bytes,
                    private_bytes,
                    shared_bytes,
                    swap_bytes,
                    io_read_bytes: io.map(|x| x.0),
                    io_write_bytes: io.map(|x| x.1),
                    io_read_bps,
                    io_write_bps,
                    gpu_util_pct: None,
                    gpu_mem_bytes: None,
                    nice: st.nice,
                    app: meta.app.clone(),
                    unit: meta.unit.clone(),
                    kthread: meta.kthread,
                };
                Some((entry, ticks, meta))
            })
            .collect();

        let mut next_meta = HashMap::with_capacity(raw.len());
        let mut next_prev = HashMap::with_capacity(raw.len());
        let mut entries = Vec::with_capacity(raw.len());
        for (entry, ticks, meta) in raw {
            next_meta.insert(entry.pid, meta);
            next_prev.insert(
                entry.pid,
                PrevSample {
                    start: entry.start,
                    ticks,
                    io_r: entry.io_read_bytes,
                    io_w: entry.io_write_bytes,
                    ts: now_s,
                },
            );
            entries.push(entry);
        }
        self.meta_cache = next_meta;
        self.prev_ticks = next_prev;
        entries.sort_by_key(|a| a.pid);
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_walker_clear_empties_caches() {
        let mut walker = ProcessWalker::new();
        let _ = walker.walk(Path::new("/"), 1.0);
        assert!(!walker.meta_cache.is_empty());
        assert!(!walker.prev_ticks.is_empty());
        walker.clear();
        assert!(walker.meta_cache.is_empty());
        assert!(walker.prev_ticks.is_empty());
    }
}
