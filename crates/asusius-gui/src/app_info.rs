// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Lazy desktop application & icon resolver (`gio::DesktopAppInfo` + XDG autostart),
//! shared across Processes, Memory, and Touchpad & Gestures (`f532e93:process_rows.py`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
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
    fn from_dinfo(dinfo: &gio::DesktopAppInfo) -> Self {
        Self {
            display_name: dinfo.name().to_string(),
            icon_str: dinfo
                .icon()
                .and_then(|i| gio::prelude::IconExt::to_string(&i).map(|s| s.to_string())),
            desktop_id: dinfo.id().map(|s| s.to_string()),
        }
    }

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
pub struct AppResolver {
    index: RefCell<Option<HashMap<String, IndexEntry>>>,
    cache: RefCell<HashMap<String, Option<ResolvedApp>>>,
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
        let mut map: HashMap<String, IndexEntry> = HashMap::new();
        for info in gio::AppInfo::all() {
            let Ok(dinfo) = info.downcast::<gio::DesktopAppInfo>() else {
                continue;
            };
            let entry = IndexEntry::from_dinfo(&dinfo);
            if let Some(id) = dinfo.id() {
                let id_s = id.as_str();
                map.entry(Self::norm_app_key(id_s))
                    .or_insert_with(|| entry.clone());
                if let Some((_, tail)) = id_s
                    .strip_suffix(".desktop")
                    .unwrap_or(id_s)
                    .rsplit_once('.')
                {
                    map.entry(Self::norm_app_key(tail))
                        .or_insert_with(|| entry.clone());
                }
            }
            if let Some(wm) = dinfo.startup_wm_class() {
                map.entry(Self::norm_app_key(wm.as_str()))
                    .or_insert_with(|| entry.clone());
            }
            if let Some(exec_raw) = dinfo.string("Exec") {
                if let Some(bin) = exec_raw.split_whitespace().next() {
                    if let Some(base) = Path::new(bin).file_name().and_then(|s| s.to_str()) {
                        let clean = base.trim_matches('"');
                        if !clean.is_empty() {
                            map.entry(Self::norm_app_key(clean))
                                .or_insert_with(|| entry.clone());
                        }
                    }
                }
            }
            let name = dinfo.name();
            if !name.is_empty() {
                map.entry(Self::norm_app_key(name.as_str()))
                    .or_insert(entry);
            }
        }
        *self.index.borrow_mut() = Some(map);
        asusius_sys::mem::trim_heap();
    }

    fn autostart_lookup(cand: &str) -> Option<gio::DesktopAppInfo> {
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
                if let Some(info) = gio::DesktopAppInfo::from_filename(&file) {
                    return Some(info);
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
            || proc_name.is_some_and(|p| p.to_ascii_lowercase().starts_with("asusius"))
        {
            let own_id = format!("{OWN_APP_ID}.desktop");
            let info = gio::DesktopAppInfo::new(&own_id);
            let res = ResolvedApp {
                display_name: info
                    .as_ref()
                    .map(|i| i.name().to_string())
                    .unwrap_or_else(|| "Asusius".into()),
                icon: info
                    .as_ref()
                    .and_then(|i| i.icon())
                    .or_else(|| Some(gio::ThemedIcon::new(OWN_APP_ID).upcast())),
                desktop_id: Some(own_id),
            };
            self.cache.borrow_mut().insert(cache_key, Some(res.clone()));
            return Some(res);
        }

        // 1. Direct DesktopAppInfo lookup
        let tail = raw_id.rsplit('.').next();
        for cand in [Some(raw_id), tail, Some(nk.as_str()), proc_name]
            .into_iter()
            .flatten()
        {
            let trimmed = cand.trim().trim_end_matches(".desktop");
            if trimmed.is_empty() {
                continue;
            }
            let did = format!("{trimmed}.desktop");
            if let Some(info) = gio::DesktopAppInfo::new(&did) {
                found = Some(ResolvedApp {
                    display_name: info.name().to_string(),
                    icon: info.icon(),
                    desktop_id: info.id().map(|s| s.to_string()),
                });
                break;
            }
            let lower_id = format!("{}.desktop", trimmed.to_ascii_lowercase());
            if lower_id != did {
                if let Some(info) = gio::DesktopAppInfo::new(&lower_id) {
                    found = Some(ResolvedApp {
                        display_name: info.name().to_string(),
                        icon: info.icon(),
                        desktop_id: info.id().map(|s| s.to_string()),
                    });
                    break;
                }
            }
        }

        // 2. Cached DesktopAppInfo index by normalized ID, StartupWMClass, or Exec binary
        if found.is_none() {
            self.ensure_index();
            if let Some(ref map) = *self.index.borrow() {
                let mut probe_keys = vec![nk.clone()];
                if let Some(pn) = proc_name {
                    probe_keys.push(Self::norm_app_key(pn));
                }
                if let Some(cmd) = cmdline {
                    if let Some(bin) = cmd.split_whitespace().next() {
                        if let Some(base) = Path::new(bin).file_name().and_then(|s| s.to_str()) {
                            probe_keys.push(Self::norm_app_key(base));
                        }
                    }
                }
                for k in probe_keys {
                    if let Some(entry) = map.get(&k) {
                        found = Some(entry.to_resolved());
                        break;
                    }
                }
            }
        }

        // 3. XDG autostart entries
        if found.is_none() {
            for cand in [raw_id, nk.as_str()] {
                if let Some(info) = Self::autostart_lookup(cand) {
                    found = Some(ResolvedApp {
                        display_name: info.name().to_string(),
                        icon: info.icon(),
                        desktop_id: info.id().map(|s| s.to_string()),
                    });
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
        let mut out = Vec::new();
        for info in gio::AppInfo::all() {
            if !info.should_show() {
                continue;
            }
            if let Ok(dinfo) = info.downcast::<gio::DesktopAppInfo>() {
                out.push(ResolvedApp {
                    display_name: dinfo.name().to_string(),
                    icon: dinfo.icon(),
                    desktop_id: dinfo.id().map(|s| s.to_string()),
                });
            }
        }
        out.sort_by(|a, b| {
            a.display_name
                .to_ascii_lowercase()
                .cmp(&b.display_name.to_ascii_lowercase())
        });
        out.dedup_by(|a, b| a.desktop_id == b.desktop_id && a.display_name == b.display_name);
        asusius_sys::mem::trim_heap();
        out
    }

    /// Drop cached desktop-entry index entries when parked/inactive to keep RAM lean.
    pub fn trim_cache(&self) {
        *self.index.borrow_mut() = None;
        if self.cache.borrow().len() > 64 {
            self.cache.borrow_mut().clear();
        }
    }
}
