// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Lazy desktop application & icon resolver (`gio::DesktopAppInfo` + XDG autostart),
//! shared across Processes, Memory, and Touchpad & Gestures (`f532e93:process_rows.py`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use gtk4::gio;
use gtk4::prelude::*;

const OWN_APP_ID: &str = crate::theme::APP_ID;
const OWN_APP_KEYS: [&str; 2] = ["asusius", "io.github.hamzagouda.asusius"];

#[derive(Debug, Clone)]
pub struct ResolvedApp {
    pub display_name: String,
    pub icon: Option<gio::Icon>,
    pub desktop_id: Option<String>,
}

#[derive(Debug, Clone)]
struct IndexEntry {
    display_name: String,
    icon_str: Option<String>,
    desktop_id: Option<String>,
}

impl IndexEntry {
    fn to_resolved(&self) -> ResolvedApp {
        ResolvedApp {
            display_name: self.display_name.clone(),
            icon: self
                .icon_str
                .as_deref()
                .and_then(|s| gio::Icon::for_string(s).ok()),
            desktop_id: self.desktop_id.clone(),
        }
    }
}

#[derive(Default)]
struct DesktopIndex {
    entries: Vec<IndexEntry>,
    keys: HashMap<String, usize>,
}

#[derive(Default)]
pub struct AppResolver {
    index: RefCell<Option<DesktopIndex>>,
    launchable: RefCell<Option<Vec<(String, String)>>>,
    cache: RefCell<HashMap<String, Option<ResolvedApp>>>,
}

#[derive(Debug, Default)]
struct ParsedDesktop {
    entry_type: String,
    name: String,
    icon: Option<String>,
    exec: Option<String>,
    wm_class: Option<String>,
    hidden: bool,
    no_display: bool,
}

fn parse_desktop_file(path: &Path) -> Option<ParsedDesktop> {
    let raw = fs::read_to_string(path).ok()?;
    let mut in_main = false;
    let mut seen_main = false;
    let mut out = ParsedDesktop::default();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if seen_main {
                break;
            }
            if trimmed == "[Desktop Entry]" {
                in_main = true;
                seen_main = true;
            }
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "Type" => out.entry_type = val.to_string(),
            "Name" if out.name.is_empty() => out.name = val.to_string(),
            "Icon" if out.icon.is_none() && !val.is_empty() => out.icon = Some(val.to_string()),
            "Exec" if out.exec.is_none() && !val.is_empty() => out.exec = Some(val.to_string()),
            "StartupWMClass" if out.wm_class.is_none() && !val.is_empty() => {
                out.wm_class = Some(val.to_string());
            }
            "Hidden" => out.hidden = val.eq_ignore_ascii_case("true"),
            "NoDisplay" => out.no_display = val.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    if out.name.is_empty() {
        return None;
    }
    Some(out)
}

fn collect_desktop_files_in(base: &Path, dir: &Path, depth: u8, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if depth < 2 {
                collect_desktop_files_in(base, &p, depth + 1, out);
            }
            continue;
        }
        if p.extension().and_then(|e| e.to_str()) != Some("desktop") {
            continue;
        }
        if let Ok(rel) = p.strip_prefix(base) {
            let desktop_id = rel.to_string_lossy().replace('/', "-");
            out.push((desktop_id, p));
        }
    }
}

fn xdg_application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".local/share")
        });
    dirs.push(data_home.join("applications"));

    let data_dirs = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for d in env::split_paths(&data_dirs) {
        if !d.as_os_str().is_empty() {
            dirs.push(d.join("applications"));
        }
    }
    for extra in [
        "/var/lib/flatpak/exports/share/applications",
        "/var/lib/snapd/desktop/applications",
    ] {
        let p = PathBuf::from(extra);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

impl AppResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn norm_app_key(raw: &str) -> String {
        let mut s = raw.trim().to_ascii_lowercase();
        if let Some(stripped) = s.strip_suffix(".desktop") {
            s = stripped.to_string();
        }
        if let Some(stripped) = s.strip_suffix(".scope") {
            s = stripped.to_string();
        }
        if let Some(stripped) = s.strip_suffix(".service") {
            s = stripped.to_string();
        }
        if let Some(rest) = s.strip_prefix("app-gnome-") {
            s = rest.to_string();
        } else if let Some(rest) = s.strip_prefix("app-flatpak-") {
            s = rest.to_string();
        } else if let Some(rest) = s.strip_prefix("app-") {
            s = rest.to_string();
        }
        // Systemd scopes often append -<pid> or -<uuid>
        if let Some((head, tail)) = s.rsplit_once('-') {
            if !tail.is_empty()
                && tail
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_hexdigit())
                && tail.len() >= 4
            {
                s = head.to_string();
            }
        }
        s.replace("\\x2d", "-")
    }

    fn ensure_index(&self) {
        if self.index.borrow().is_some() {
            return;
        }
        let mut entries: Vec<IndexEntry> = Vec::new();
        let mut keys: HashMap<String, usize> = HashMap::new();
        let mut launchable: Vec<(String, String)> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        for base in xdg_application_dirs() {
            if !base.is_dir() {
                continue;
            }
            let mut files = Vec::new();
            collect_desktop_files_in(&base, &base, 0, &mut files);
            for (desktop_id, path) in files {
                if !seen_ids.insert(desktop_id.clone()) {
                    continue;
                }
                let Some(parsed) = parse_desktop_file(&path) else {
                    continue;
                };
                if !parsed.entry_type.is_empty() && parsed.entry_type != "Application" {
                    continue;
                }
                if !parsed.hidden && !parsed.no_display {
                    launchable.push((desktop_id.clone(), parsed.name.clone()));
                }
                let idx = entries.len();
                let exec_bin = parsed.exec.as_deref().and_then(|ex| {
                    ex.split_whitespace().next().and_then(|bin| {
                        Path::new(bin)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .map(|s| s.trim_matches('"').to_string())
                            .filter(|s| !s.is_empty())
                    })
                });
                entries.push(IndexEntry {
                    display_name: parsed.name.clone(),
                    icon_str: parsed.icon,
                    desktop_id: Some(desktop_id.clone()),
                });
                keys.entry(Self::norm_app_key(&desktop_id)).or_insert(idx);
                if let Some((_, tail)) = desktop_id
                    .strip_suffix(".desktop")
                    .unwrap_or(&desktop_id)
                    .rsplit_once('.')
                {
                    keys.entry(Self::norm_app_key(tail)).or_insert(idx);
                }
                if let Some(ref wm) = parsed.wm_class {
                    keys.entry(Self::norm_app_key(wm)).or_insert(idx);
                }
                if let Some(ref clean) = exec_bin {
                    keys.entry(Self::norm_app_key(clean)).or_insert(idx);
                }
                keys.entry(Self::norm_app_key(&parsed.name)).or_insert(idx);
            }
        }
        launchable.sort_by_key(|a| a.1.to_ascii_lowercase());
        launchable.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        *self.index.borrow_mut() = Some(DesktopIndex { entries, keys });
        *self.launchable.borrow_mut() = Some(launchable);
    }

    fn autostart_lookup(cand: &str) -> Option<ResolvedApp> {
        let home_auto = env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(".config")
            })
            .join("autostart");
        for dir in [PathBuf::from("/etc/xdg/autostart"), home_auto] {
            let file = dir.join(format!("{cand}.desktop"));
            if file.is_file() {
                if let Some(parsed) = parse_desktop_file(&file) {
                    return Some(ResolvedApp {
                        display_name: parsed.name,
                        icon: parsed
                            .icon
                            .as_deref()
                            .and_then(|s| gio::Icon::for_string(s).ok()),
                        desktop_id: Some(format!("{cand}.desktop")),
                    });
                }
            }
        }
        None
    }

    /// Resolve a friendly desktop name and `gio::Icon` for an application ID / unit / process.
    pub fn resolve_app(
        &self,
        raw_id: &str,
        proc_name: Option<&str>,
        cmdline: Option<&str>,
        launched: bool,
    ) -> Option<ResolvedApp> {
        let cache_key = format!(
            "{}|{}|{}|{}",
            raw_id,
            proc_name.unwrap_or(""),
            launched as u8,
            cmdline
                .and_then(|c| c.split_whitespace().next())
                .unwrap_or("")
        );
        if let Some(hit) = self.cache.borrow().get(&cache_key) {
            return hit.clone();
        }

        let nk = Self::norm_app_key(raw_id);
        let mut found: Option<ResolvedApp> = None;

        if OWN_APP_KEYS.contains(&nk.as_str())
            || ((nk.is_empty() || nk == "asusius")
                && proc_name.is_some_and(|p| p.to_ascii_lowercase().starts_with("asusius")))
        {
            let own_id = format!("{OWN_APP_ID}.desktop");
            self.ensure_index();
            let indexed = self.index.borrow().as_ref().and_then(|idx_map| {
                idx_map
                    .keys
                    .get(&Self::norm_app_key(&own_id))
                    .and_then(|&i| idx_map.entries.get(i))
                    .cloned()
            });
            let res = indexed
                .map(|e| e.to_resolved())
                .unwrap_or_else(|| ResolvedApp {
                    display_name: "Asusius".into(),
                    icon: Some(gio::ThemedIcon::new(OWN_APP_ID).upcast()),
                    desktop_id: Some(own_id),
                });
            self.cache.borrow_mut().insert(cache_key, Some(res.clone()));
            return Some(res);
        }

        // 1. Pure-Rust cached XDG `.desktop` index lookup (never invokes `gio::AppInfo::all()`)
        self.ensure_index();
        if let Some(ref idx_map) = *self.index.borrow() {
            let tail = raw_id.rsplit('.').next();
            let mut primary_keys = vec![Self::norm_app_key(raw_id), nk.clone()];
            if let Some(t) = tail {
                primary_keys.push(Self::norm_app_key(t));
            }
            for k in &primary_keys {
                if !k.is_empty() {
                    if let Some(&idx) = idx_map.keys.get(k) {
                        if let Some(entry) = idx_map.entries.get(idx) {
                            found = Some(entry.to_resolved());
                            break;
                        }
                    }
                }
            }
            if found.is_none() {
                let mut proc_keys = Vec::new();
                if let Some(pn) = proc_name {
                    proc_keys.push(Self::norm_app_key(pn));
                }
                if let Some(cmd) = cmdline {
                    if let Some(bin) = cmd.split_whitespace().next() {
                        if let Some(base) = Path::new(bin).file_name().and_then(|s| s.to_str()) {
                            proc_keys.push(Self::norm_app_key(base));
                        }
                    }
                }
                let own_desktop = format!("{OWN_APP_ID}.desktop");
                for k in proc_keys {
                    if !k.is_empty() {
                        if let Some(&idx) = idx_map.keys.get(&k) {
                            if let Some(entry) = idx_map.entries.get(idx) {
                                // Never let a child `asusius*` process hijack an unrelated cgroup scope
                                if launched
                                    && !nk.is_empty()
                                    && entry.desktop_id.as_deref() == Some(own_desktop.as_str())
                                {
                                    continue;
                                }
                                found = Some(entry.to_resolved());
                                break;
                            }
                        }
                    }
                }
            }
        }

        // 2. XDG autostart entries
        if found.is_none() {
            for cand in [raw_id, nk.as_str()] {
                if let Some(res) = Self::autostart_lookup(cand) {
                    found = Some(res);
                    break;
                }
            }
        }

        // 4. Fallback formatting for launched app scopes without desktop files
        if found.is_none() && launched {
            let base = raw_id
                .rsplit('.')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(raw_id);
            let pretty = base
                .replace(['-', '_'], " ")
                .split_whitespace()
                .map(|w| {
                    let mut ch = w.chars();
                    match ch.next() {
                        Some(first) => {
                            let mut s = first.to_uppercase().to_string();
                            s.push_str(ch.as_str());
                            s
                        }
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            found = Some(ResolvedApp {
                display_name: if pretty.is_empty() {
                    raw_id.to_string()
                } else {
                    pretty
                },
                icon: None,
                desktop_id: None,
            });
        }

        if self.cache.borrow().len() >= 512 {
            self.cache.borrow_mut().clear();
        }
        self.cache.borrow_mut().insert(cache_key, found.clone());
        found
    }

    pub fn all_launchable_apps(&self) -> Vec<ResolvedApp> {
        self.ensure_index();
        self.launchable
            .borrow()
            .as_ref()
            .map(|list| {
                list.iter()
                    .map(|(desktop_id, display_name)| ResolvedApp {
                        display_name: display_name.clone(),
                        icon: None,
                        desktop_id: Some(desktop_id.clone()),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Trim cached resolutions, desktop index, and launchable list when parked/inactive
    /// so directories are only held in memory when actively needed.
    pub fn trim_cache(&self) {
        let mut cache = self.cache.borrow_mut();
        cache.clear();
        cache.shrink_to_fit();
        drop(cache);
        *self.index.borrow_mut() = None;
        *self.launchable.borrow_mut() = None;
    }
}
