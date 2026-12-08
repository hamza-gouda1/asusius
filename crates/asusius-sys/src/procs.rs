// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use rayon::prelude::*;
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    pub swap_bytes: Option<u64>,
    pub io_read_bytes: Option<u64>,
    pub io_write_bytes: Option<u64>,
    pub app: Option<String>,
    pub unit: Option<String>,
    pub kthread: bool,
}

#[derive(Debug, Clone)]
struct CachedMeta {
    start: u64,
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
    ts: f64,
}

#[derive(Debug, Default)]
pub struct ProcessWalker {
    meta_cache: HashMap<u32, CachedMeta>,
    prev_ticks: HashMap<u32, PrevSample>,
    page_size: u64,
    clk_tck: f64,
}

impl ProcessWalker {
    pub fn new() -> Self {
        let page_size = rustix::param::page_size() as u64;
        let clk_tck = rustix::param::clock_ticks_per_second() as f64;
        Self {
            meta_cache: HashMap::new(),
            prev_ticks: HashMap::new(),
            page_size: page_size.max(4096),
            clk_tck: clk_tck.max(1.0),
        }
    }

    /// Walk `/proc` (or `<root>/proc`) in parallel using `rayon`.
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
        let meta_ref = &self.meta_cache;
        let prev_ref = &self.prev_ticks;

        let raw: Vec<(ProcEntry, u64, CachedMeta)> = pids
            .into_par_iter()
            .filter_map(|pid| {
                let pdir = proc_dir.join(pid.to_string());
                let stat_bytes = fs::read(pdir.join("stat")).ok()?;
                let st = parse_pid_stat(&stat_bytes)?;
                let ticks = st.utime.saturating_add(st.stime);

                let status_bytes = fs::read(pdir.join("status")).ok();
                let swap_bytes = status_bytes.as_deref().and_then(parse_vmswap);

                let meta =
                    if let Some(cached) = meta_ref.get(&pid).filter(|m| m.start == st.starttime) {
                        cached.clone()
                    } else {
                        let cmd_bytes = fs::read(pdir.join("cmdline")).unwrap_or_default();
                        let kthread = cmd_bytes.is_empty() || st.ppid == 2 || pid == 2;
                        let cmdline = if cmd_bytes.is_empty() {
                            format!("[{}]", st.comm)
                        } else {
                            cmd_bytes
                                .split(|&b| b == 0)
                                .filter(|s| !s.is_empty())
                                .map(|s| String::from_utf8_lossy(s).into_owned())
                                .collect::<Vec<_>>()
                                .join(" ")
                        };
                        let uid = status_bytes.as_deref().and_then(parse_uid);
                        let (app, unit) = fs::read_to_string(pdir.join("cgroup"))
                            .ok()
                            .map(|c| app_from_cgroup(&c))
                            .unwrap_or((None, None));
                        CachedMeta {
                            start: st.starttime,
                            cmdline,
                            uid,
                            app,
                            unit,
                            kthread,
                        }
                    };

                let io = fs::read(pdir.join("io")).ok().and_then(|b| parse_io(&b));
                let cpu_pct = prev_ref
                    .get(&pid)
                    .filter(|p| p.start == st.starttime && now_s > p.ts)
                    .map(|p| {
                        let dt = now_s - p.ts;
                        let dticks = ticks.saturating_sub(p.ticks) as f64;
                        ((dticks / clk_tck) / dt) * 100.0
                    })
                    .unwrap_or(0.0);

                let entry = ProcEntry {
                    pid,
                    ppid: st.ppid,
                    start: st.starttime,
                    name: st.comm,
                    cmdline: meta.cmdline.clone(),
                    uid: meta.uid,
                    state: st.state,
                    threads: st.threads,
                    cpu_pct: (cpu_pct * 10.0).round() / 10.0,
                    rss_bytes: st.rss_pages.saturating_mul(page_size),
                    swap_bytes,
                    io_read_bytes: io.map(|x| x.0),
                    io_write_bytes: io.map(|x| x.1),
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
