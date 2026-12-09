// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;

use asusius_core::config::{prepare_private_dir, FAKE_ROOT_ENV, STATE_DIR_ENV};
use asusius_core::models::{ChangelogEntry, RepoProbeResult, SourceResult, UpdateItem};
use asusius_core::{AsusiusError, Result};
use rustix::fs::{flock, FlockOperation};
use serde::{Deserialize, Serialize};

use crate::apt_preflight::{
    discover_apt_origins, probe_origins, ProxyConfig, DEFAULT_PREFLIGHT_TIMEOUT,
};
use crate::changelog::build_changelog_entry;
use crate::snapd::SnapdClient;

pub const HISTORY_MAX_BYTES: usize = 1 << 20;
pub const HISTORY_MAX_RECORDS: usize = 500;

pub type UpdatesFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateSource {
    Apt,
    Snap,
    Flatpak,
    Fwupd,
}

impl UpdateSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Snap => "snap",
            Self::Flatpak => "flatpak",
            Self::Fwupd => "fwupd",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Apt => "System packages",
            Self::Snap => "Snaps",
            Self::Flatpak => "Flatpak apps",
            Self::Fwupd => "Firmware",
        }
    }
}

pub fn item_is_waiting(item: &UpdateItem) -> bool {
    if item
        .extra
        .get("held")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || item
            .extra
            .get("phased")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        return true;
    }
    item.extra
        .get("blocker")
        .and_then(|b| b.get("blocker"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| matches!(s, "held" | "phased" | "rollout"))
}

pub fn item_repo(item: &UpdateItem) -> Option<&str> {
    item.extra
        .get("origin")
        .or_else(|| item.extra.get("repo"))
        .and_then(|v| v.as_str())
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct UpdatesReport {
    pub checked_ts: f64,
    pub sources: Vec<SourceResult>,
    pub reboot_required: bool,
    pub reboot_reasons: Vec<String>,
    pub preflight: Vec<RepoProbeResult>,
    pub fake: bool,
}

impl UpdatesReport {
    pub fn items(&self) -> Vec<&UpdateItem> {
        self.sources.iter().flat_map(|s| s.items.iter()).collect()
    }

    pub fn update_count(&self) -> usize {
        self.items()
            .into_iter()
            .filter(|i| i.apply_method != "reboot" && !item_is_waiting(i))
            .count()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ApplySelection {
    pub excluded_ids: BTreeSet<String>,
    pub excluded_repos: BTreeSet<String>,
    pub skip_unreachable_repos: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateProgress {
    pub source: String,
    pub stage: String,
    pub fraction: f64,
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionDiff {
    pub id: String,
    pub name: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

pub fn diff_package_versions(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<VersionDiff> {
    let mut keys = BTreeSet::new();
    keys.extend(before.keys().cloned());
    keys.extend(after.keys().cloned());
    let mut out = Vec::new();
    for id in keys {
        let b = before.get(&id);
        let a = after.get(&id);
        if b != a {
            let name = id.split(':').nth(1).unwrap_or(&id).to_string();
            out.push(VersionDiff {
                id,
                name,
                before: b.cloned(),
                after: a.cloned(),
            });
        }
    }
    out
}

pub fn filter_selected_items<'a>(
    report: &'a UpdatesReport,
    selection: &ApplySelection,
) -> Vec<&'a UpdateItem> {
    let unreachable_repos: Vec<&RepoProbeResult> = if selection.skip_unreachable_repos {
        report.preflight.iter().filter(|r| !r.reachable).collect()
    } else {
        Vec::new()
    };

    report
        .items()
        .into_iter()
        .filter(|item| item.apply_method != "reboot" && !item_is_waiting(item))
        .filter(|item| !selection.excluded_ids.contains(&item.id))
        .filter(|item| item_repo(item).is_none_or(|r| !selection.excluded_repos.contains(r)))
        .filter(|item| {
            item_repo(item).is_none_or(|r| {
                !unreachable_repos
                    .iter()
                    .any(|p| p.host == r || p.origin_url == r || p.origin_url.contains(r))
            })
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateRunItem {
    pub id: String,
    pub source: String,
    pub name: String,
    #[serde(default)]
    pub old_version: Option<String>,
    #[serde(default)]
    pub new_version: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateRunRecord {
    pub started_ts: f64,
    pub finished_ts: f64,
    #[serde(default = "default_manual")]
    pub trigger: String,
    #[serde(default)]
    pub reboot_required: bool,
    #[serde(default)]
    pub items: Vec<UpdateRunItem>,
    #[serde(default)]
    pub diffs: Vec<VersionDiff>,
}

fn default_manual() -> String {
    "manual".into()
}

pub fn default_updates_history_path() -> PathBuf {
    if let Ok(p) = std::env::var(STATE_DIR_ENV) {
        if !p.is_empty() {
            return PathBuf::from(p).join("updates-history.jsonl");
        }
    }
    if let Ok(fake) = std::env::var(FAKE_ROOT_ENV) {
        if !fake.is_empty() {
            return PathBuf::from(fake)
                .join("fake-cache")
                .join("updates-history.jsonl");
        }
    }
    asusius_core::config::state_dir().join("updates-history.jsonl")
}

#[derive(Debug, Clone)]
pub struct UpdatesHistoryStore {
    path: PathBuf,
    max_bytes: usize,
    max_records: usize,
}

impl Default for UpdatesHistoryStore {
    fn default() -> Self {
        Self::new(default_updates_history_path())
    }
}

impl UpdatesHistoryStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            max_bytes: HISTORY_MAX_BYTES,
            max_records: HISTORY_MAX_RECORDS,
        }
    }

    pub fn with_limits(mut self, max_bytes: usize, max_records: usize) -> Self {
        self.max_bytes = max_bytes.max(512);
        self.max_records = max_records.max(1);
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&self, run: &UpdateRunRecord) -> Result<()> {
        let mut line = serde_json::to_vec(run)
            .map_err(|e| AsusiusError::Validation(format!("history JSON encode: {e}")))?;
        line.push(b'\n');
        if line.len() > HISTORY_MAX_BYTES {
            return Err(AsusiusError::Validation(
                "one update history entry exceeds 1 MiB".into(),
            ));
        }
        let parent = self
            .path
            .parent()
            .ok_or_else(|| AsusiusError::Io("updates history path has no parent".into()))?;
        prepare_private_dir(parent)?;
        let lock_path = parent.join(format!(
            "{}.lock",
            self.path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("updates-history.jsonl")
        ));
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(0o400000)
            .mode(0o600)
            .open(&lock_path)?;
        flock(&lock_file, FlockOperation::LockExclusive)
            .map_err(|e| AsusiusError::Io(format!("history flock failed: {e}")))?;

        let cur_len = fs::metadata(&self.path)
            .map(|m| m.len() as usize)
            .unwrap_or(0);
        if cur_len > 0 && cur_len + line.len() > self.max_bytes {
            let rotated = parent.join(format!(
                "{}.1",
                self.path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("updates-history.jsonl")
            ));
            let _ = fs::rename(&self.path, rotated);
        }
        let mut f = OpenOptions::new()
            .append(true)
            .create(true)
            .custom_flags(0o400000)
            .mode(0o600)
            .open(&self.path)?;
        f.write_all(&line)?;
        f.flush()?;
        Ok(())
    }

    fn read_lines_bounded(path: &Path) -> Vec<String> {
        let Ok(mut f) = OpenOptions::new()
            .read(true)
            .custom_flags(0o400000)
            .open(path)
        else {
            return Vec::new();
        };
        let Ok(meta) = f.metadata() else {
            return Vec::new();
        };
        if !meta.is_file() {
            return Vec::new();
        }
        let size = meta.len() as usize;
        let start = size.saturating_sub(HISTORY_MAX_BYTES);
        if start > 0 && f.seek(SeekFrom::Start(start as u64)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::new();
        if f.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&buf);
        let lines: Vec<String> = text.lines().map(ToString::to_string).collect();
        if start > 0 && !lines.is_empty() {
            lines[1..].to_vec()
        } else {
            lines
        }
    }

    pub fn read(&self, source: Option<&str>, since_ts: Option<f64>) -> Vec<UpdateRunRecord> {
        let mut raw_lines = Vec::new();
        let rotated = self.path.with_file_name(format!(
            "{}.1",
            self.path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("updates-history.jsonl")
        ));
        if rotated.is_file() {
            raw_lines.extend(Self::read_lines_bounded(&rotated));
        }
        if self.path.is_file() {
            raw_lines.extend(Self::read_lines_bounded(&self.path));
        }
        let mut runs = Vec::new();
        for line in raw_lines.into_iter().rev() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            let Ok(mut rec) = serde_json::from_str::<UpdateRunRecord>(t) else {
                continue;
            };
            if let Some(since) = since_ts {
                if rec.finished_ts < since {
                    continue;
                }
            }
            if let Some(src) = source {
                rec.items.retain(|i| i.source == src);
                if rec.items.is_empty() {
                    continue;
                }
            }
            runs.push(rec);
            if runs.len() >= self.max_records {
                break;
            }
        }
        runs
    }
}

pub trait UpdatesRunner: Send + Sync {
    fn check(&self, sys_root: &Path) -> UpdatesFuture<'_, Result<UpdatesReport>>;
    fn apply<'a>(
        &'a self,
        report: &'a UpdatesReport,
        selection: &'a ApplySelection,
    ) -> UpdatesFuture<'a, Result<UpdateRunRecord>>;
    fn fetch_changelog<'a>(
        &'a self,
        item: &'a UpdateItem,
    ) -> UpdatesFuture<'a, Result<ChangelogEntry>>;
}

#[derive(Default)]
pub struct SystemUpdatesRunner {
    snapd: SnapdClient,
}

impl UpdatesRunner for SystemUpdatesRunner {
    fn check(&self, sys_root: &Path) -> UpdatesFuture<'_, Result<UpdatesReport>> {
        let root = sys_root.to_path_buf();
        Box::pin(async move {
            let origins = discover_apt_origins(&root);
            let proxy = ProxyConfig::from_root_and_env(&root);
            let preflight = if origins.is_empty() {
                Vec::new()
            } else {
                probe_origins(&origins, &proxy, DEFAULT_PREFLIGHT_TIMEOUT).await
            };
            let mut sources = Vec::new();
            let snap_src = self.snapd.check().await;
            if snap_src.available || !snap_src.error.is_empty() {
                sources.push(snap_src);
            }
            let reboot_required = root.join("var/run/reboot-required").exists()
                || root.join("run/reboot-required").exists();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            Ok(UpdatesReport {
                checked_ts: now,
                sources,
                reboot_required,
                reboot_reasons: if reboot_required {
                    vec!["kernel or core system library update".into()]
                } else {
                    Vec::new()
                },
                preflight,
                fake: root != Path::new("/"),
            })
        })
    }

    fn apply<'a>(
        &'a self,
        report: &'a UpdatesReport,
        selection: &'a ApplySelection,
    ) -> UpdatesFuture<'a, Result<UpdateRunRecord>> {
        Box::pin(async move {
            let selected = filter_selected_items(report, selection);
            let started_ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            if selection.dry_run {
                let items = selected
                    .into_iter()
                    .map(|i| UpdateRunItem {
                        id: i.id.clone(),
                        source: i.source.clone(),
                        name: i.name.clone(),
                        old_version: i.current.clone(),
                        new_version: i.available.clone(),
                        status: "dry_run".into(),
                        error: None,
                    })
                    .collect();
                return Ok(UpdateRunRecord {
                    started_ts,
                    finished_ts: started_ts,
                    trigger: "manual".into(),
                    reboot_required: false,
                    items,
                    diffs: Vec::new(),
                });
            }
            let mut run_items = Vec::with_capacity(selected.len());
            let snap_names: Vec<String> = selected
                .iter()
                .filter(|i| i.source == "snap")
                .map(|i| i.name.clone())
                .collect();
            if !snap_names.is_empty() {
                match self.snapd.start_refresh(&snap_names).await {
                    Ok(_) => {
                        for i in selected.iter().filter(|i| i.source == "snap") {
                            run_items.push(UpdateRunItem {
                                id: i.id.clone(),
                                source: i.source.clone(),
                                name: i.name.clone(),
                                old_version: i.current.clone(),
                                new_version: i.available.clone(),
                                status: "installed".into(),
                                error: None,
                            });
                        }
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        for i in selected.iter().filter(|i| i.source == "snap") {
                            run_items.push(UpdateRunItem {
                                id: i.id.clone(),
                                source: i.source.clone(),
                                name: i.name.clone(),
                                old_version: i.current.clone(),
                                new_version: i.available.clone(),
                                status: "failed".into(),
                                error: Some(msg.clone()),
                            });
                        }
                    }
                }
            }
            for i in selected.into_iter().filter(|i| i.source != "snap") {
                run_items.push(UpdateRunItem {
                    id: i.id.clone(),
                    source: i.source.clone(),
                    name: i.name.clone(),
                    old_version: i.current.clone(),
                    new_version: i.available.clone(),
                    status: "pending".into(),
                    error: Some(
                        "packagekit/flatpak/fwupd interactive transaction deferred to helper"
                            .into(),
                    ),
                });
            }
            let finished_ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(started_ts);
            Ok(UpdateRunRecord {
                started_ts,
                finished_ts,
                trigger: "manual".into(),
                reboot_required: run_items
                    .iter()
                    .any(|it| it.status == "installed" && it.name.starts_with("linux-")),
                items: run_items,
                diffs: Vec::new(),
            })
        })
    }

    fn fetch_changelog<'a>(
        &'a self,
        item: &'a UpdateItem,
    ) -> UpdatesFuture<'a, Result<ChangelogEntry>> {
        Box::pin(async move {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let raw = format!(
                "{} ({} -> {})\n  * Updated package release from {}",
                item.name,
                item.current.as_deref().unwrap_or("?"),
                item.available.as_deref().unwrap_or("?"),
                item_repo(item).unwrap_or(&item.source),
            );
            Ok(build_changelog_entry(
                &item.name,
                &item.source,
                item.current.as_deref(),
                item.available.as_deref(),
                &raw,
                now,
            ))
        })
    }
}

#[derive(Debug)]
pub struct FakeUpdatesRunner {
    pub report: Mutex<UpdatesReport>,
    pub fail_ids: Mutex<BTreeSet<String>>,
    pub changelogs: Mutex<BTreeMap<String, String>>,
}

impl Default for FakeUpdatesRunner {
    fn default() -> Self {
        let sources = vec![
            SourceResult {
                source: "apt".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                info: BTreeMap::new(),
                duration_s: 0.12,
                items: vec![
                    UpdateItem {
                        id: "apt:openssl:amd64".into(),
                        source: "apt".into(),
                        name: "openssl".into(),
                        current: Some("3.0.13-0ubuntu3.4".into()),
                        available: Some("3.0.13-0ubuntu3.5".into()),
                        size: Some(1_420_000),
                        security: true,
                        description: "Secure Sockets Layer toolkit".into(),
                        needs_reboot: false,
                        apply_method: "packagekit".into(),
                        kind: "library".into(),
                        extra: BTreeMap::from([(
                            "origin".into(),
                            serde_json::json!("security.ubuntu.com"),
                        )]),
                    },
                    UpdateItem {
                        id: "apt:mesa-vulkan-drivers:amd64".into(),
                        source: "apt".into(),
                        name: "mesa-vulkan-drivers".into(),
                        current: Some("24.0.9".into()),
                        available: Some("24.2.8".into()),
                        size: Some(14_200_000),
                        security: false,
                        description: "Mesa Vulkan graphics drivers".into(),
                        needs_reboot: false,
                        apply_method: "packagekit".into(),
                        kind: "driver".into(),
                        extra: BTreeMap::from([(
                            "origin".into(),
                            serde_json::json!("archive.ubuntu.com"),
                        )]),
                    },
                ],
            },
            SourceResult {
                source: "snap".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                info: BTreeMap::new(),
                duration_s: 0.08,
                items: vec![UpdateItem {
                    id: "snap:firefox".into(),
                    source: "snap".into(),
                    name: "firefox".into(),
                    current: Some("133.0".into()),
                    available: Some("134.0".into()),
                    size: Some(260_000_000),
                    security: false,
                    description: "Mozilla Firefox web browser".into(),
                    needs_reboot: false,
                    apply_method: "snapd".into(),
                    kind: "app".into(),
                    extra: BTreeMap::from([("origin".into(), serde_json::json!("snapcraft.io"))]),
                }],
            },
        ];
        Self {
            report: Mutex::new(UpdatesReport {
                checked_ts: 1_700_000_000.0,
                sources,
                reboot_required: false,
                reboot_reasons: Vec::new(),
                preflight: vec![RepoProbeResult {
                    origin_url: "https://security.ubuntu.com/ubuntu".into(),
                    host: "security.ubuntu.com".into(),
                    reachable: true,
                    status_code: Some(200),
                    latency_ms: 28,
                    error: None,
                    skipped: false,
                }],
                fake: true,
            }),
            fail_ids: Mutex::new(BTreeSet::new()),
            changelogs: Mutex::new(BTreeMap::from([(
                "apt:openssl:amd64".into(),
                "openssl (3.0.13-0ubuntu3.5)\n  * Fix CVE-2025-12345 and USN-9999-1 in TLS parser."
                    .into(),
            )])),
        }
    }
}

impl UpdatesRunner for FakeUpdatesRunner {
    fn check(&self, _sys_root: &Path) -> UpdatesFuture<'_, Result<UpdatesReport>> {
        Box::pin(async move {
            Ok(self
                .report
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?
                .clone())
        })
    }

    fn apply<'a>(
        &'a self,
        report: &'a UpdatesReport,
        selection: &'a ApplySelection,
    ) -> UpdatesFuture<'a, Result<UpdateRunRecord>> {
        Box::pin(async move {
            let selected = filter_selected_items(report, selection);
            let fail = self
                .fail_ids
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            let mut before = BTreeMap::new();
            let mut after = BTreeMap::new();
            let mut items = Vec::with_capacity(selected.len());
            for item in selected {
                if let Some(ref cur) = item.current {
                    before.insert(item.id.clone(), cur.clone());
                }
                if selection.dry_run {
                    if let Some(ref cur) = item.current {
                        after.insert(item.id.clone(), cur.clone());
                    }
                    items.push(UpdateRunItem {
                        id: item.id.clone(),
                        source: item.source.clone(),
                        name: item.name.clone(),
                        old_version: item.current.clone(),
                        new_version: item.available.clone(),
                        status: "dry_run".into(),
                        error: None,
                    });
                } else if fail.contains(&item.id) {
                    if let Some(ref cur) = item.current {
                        after.insert(item.id.clone(), cur.clone());
                    }
                    items.push(UpdateRunItem {
                        id: item.id.clone(),
                        source: item.source.clone(),
                        name: item.name.clone(),
                        old_version: item.current.clone(),
                        new_version: item.available.clone(),
                        status: "failed".into(),
                        error: Some("simulated package failure".into()),
                    });
                } else {
                    if let Some(ref av) = item.available {
                        after.insert(item.id.clone(), av.clone());
                    }
                    items.push(UpdateRunItem {
                        id: item.id.clone(),
                        source: item.source.clone(),
                        name: item.name.clone(),
                        old_version: item.current.clone(),
                        new_version: item.available.clone(),
                        status: "installed".into(),
                        error: None,
                    });
                }
            }
            let diffs = diff_package_versions(&before, &after);
            Ok(UpdateRunRecord {
                started_ts: report.checked_ts,
                finished_ts: report.checked_ts + 2.5,
                trigger: "manual".into(),
                reboot_required: false,
                items,
                diffs,
            })
        })
    }

    fn fetch_changelog<'a>(
        &'a self,
        item: &'a UpdateItem,
    ) -> UpdatesFuture<'a, Result<ChangelogEntry>> {
        Box::pin(async move {
            let map = self
                .changelogs
                .lock()
                .map_err(|_| AsusiusError::Backend("lock poisoned".into()))?;
            let raw = map.get(&item.id).cloned().unwrap_or_else(|| {
                format!("{} {}", item.name, item.available.as_deref().unwrap_or(""))
            });
            Ok(build_changelog_entry(
                &item.name,
                &item.source,
                item.current.as_deref(),
                item.available.as_deref(),
                &raw,
                1_700_000_000,
            ))
        })
    }
}
