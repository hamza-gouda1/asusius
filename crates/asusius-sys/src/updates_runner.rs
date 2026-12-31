// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use asusius_core::config::{
    cache_dir, prepare_private_dir, write_json_atomic, FAKE_ROOT_ENV, STATE_DIR_ENV,
};
use asusius_core::models::{ChangelogEntry, RepoProbeResult, SourceResult, UpdateItem};
use asusius_core::{AsusiusError, Result};
use futures_util::StreamExt;
use rustix::fs::{flock, FlockOperation};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::apt_preflight::{
    discover_apt_origins, probe_origins, ProxyConfig, DEFAULT_PREFLIGHT_TIMEOUT,
};
use crate::changelog::{build_changelog_entry, is_valid_package_name};
use crate::snapd::SnapdClient;

pub const HISTORY_MAX_BYTES: usize = 1 << 20;
pub const HISTORY_MAX_RECORDS: usize = 500;

const PK_BUS: &str = "org.freedesktop.PackageKit";
const PK_PATH: &str = "/org/freedesktop/PackageKit";
const PK_TX_IFACE: &str = "org.freedesktop.PackageKit.Transaction";
const PK_TX_FLAG_ONLY_TRUSTED: u64 = 1 << 1;
const PK_EXIT_SUCCESS: u32 = 1;
const PK_EXIT_CANCELLED: u32 = 3;
const PK_REFRESH_TIMEOUT_NORMAL: Duration = Duration::from_secs(45);
const PK_REFRESH_TIMEOUT_UNREACHABLE: Duration = Duration::from_secs(20);
const PK_REFRESH_CANCEL_GRACE: Duration = Duration::from_secs(2);
const FWUPD_REFRESH_TIMEOUT: Duration = Duration::from_secs(15);
const FLATPAK_REMOTE_LS_TIMEOUT: Duration = Duration::from_secs(25);
const APT_CMD_TIMEOUT: Duration = Duration::from_secs(30);
const FLATPAK_CMD_TIMEOUT: Duration = Duration::from_secs(30);
const FWUPD_CMD_TIMEOUT: Duration = Duration::from_secs(20);

async fn run_cmd_bounded(
    mut cmd: Command,
    timeout: Duration,
) -> std::io::Result<std::process::Output> {
    cmd.kill_on_drop(true);
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(res) => res,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("command timed out after {}s", timeout.as_secs()),
        )),
    }
}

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
        .is_some_and(|s| {
            matches!(
                s,
                "held" | "held-dependency" | "phased" | "rollout" | "conflict"
            )
        })
        || item
            .extra
            .get("apply_method")
            .and_then(|v| v.as_str())
            .is_some_and(|m| m == "none")
}

pub fn item_repo(item: &UpdateItem) -> Option<&str> {
    item.extra
        .get("repo_host")
        .or_else(|| item.extra.get("origin"))
        .or_else(|| item.extra.get("repo"))
        .and_then(|v| v.as_str())
}

fn canon_host(raw: &str) -> String {
    let t = raw.trim().to_ascii_lowercase();
    t.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&t)
        .to_string()
}

fn parsed_host_and_port(raw: &str) -> Option<(String, u16)> {
    let u = url::Url::parse(raw).ok()?;
    let scheme = u.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }
    let host = canon_host(u.host_str()?);
    let port = u.port_or_known_default().unwrap_or(80);
    Some((host, port))
}

fn normalized_host(raw: &str) -> Option<String> {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(canon_host))
}

fn is_host_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':')
}

fn contains_host_boundary(haystack: &str, needle: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    let mut off = 0;
    while let Some(pos) = haystack[off..].find(needle) {
        let start = off + pos;
        let end = start + nb.len();
        let left_ok = start == 0 || !is_host_char(hb[start - 1]);
        let right_ok = end == hb.len() || !is_host_char(hb[end]);
        if left_ok && right_ok {
            return true;
        }
        let step = haystack[start..].chars().next().map_or(1, char::len_utf8);
        off = start + step;
    }
    false
}

/// True if `item`'s recorded repository metadata matches `host_or_url`.
pub fn item_matches_repo_host(item: &UpdateItem, host_or_url: &str) -> bool {
    let target = host_or_url
        .trim()
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    let target_canon = canon_host(&target);
    let target_hp = parsed_host_and_port(&target);
    let target_host = normalized_host(&target);

    let has_structured = item
        .extra
        .get("repo_host")
        .or_else(|| item.extra.get("repo_url"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());

    for key in ["repo_url", "repo_host"] {
        let Some(raw) = item.extra.get(key).and_then(|v| v.as_str()) else {
            continue;
        };
        let val = raw.trim().trim_end_matches('/').to_ascii_lowercase();
        if val.is_empty() {
            continue;
        }
        let val_hp = parsed_host_and_port(&val);
        if let (Some(vhp), Some(thp)) = (&val_hp, &target_hp) {
            return vhp == thp;
        }
        if let Some((vh, _)) = &val_hp {
            if *vh == target_canon {
                return true;
            }
            continue;
        }
        let val_canon = canon_host(&val);
        if val_canon == target_canon {
            return true;
        }
        if let Some(ref th) = target_host {
            if val_canon == *th {
                return true;
            }
        }
    }

    if has_structured {
        return false;
    }

    for key in ["origin", "repo"] {
        let Some(raw) = item.extra.get(key).and_then(|v| v.as_str()) else {
            continue;
        };
        let val = raw.trim().trim_end_matches('/').to_ascii_lowercase();
        if val.is_empty() {
            continue;
        }
        let val_hp = parsed_host_and_port(&val);
        if let (Some(vhp), Some(thp)) = (&val_hp, &target_hp) {
            if vhp == thp {
                return true;
            }
            continue;
        }
        if let Some((vh, _)) = &val_hp {
            if *vh == target_canon {
                return true;
            }
            continue;
        }
        let val_canon = canon_host(&val);
        if val_canon == target_canon {
            return true;
        }
        if let Some(ref th) = target_host {
            if val_canon == *th {
                return true;
            }
        }
        if contains_host_boundary(&val, &target_canon) {
            return true;
        }
        // Only match `target.contains(val)` when `val` itself looks like a host or URL,
        // avoiding false positives from short suite tags such as "stable".
        if (val.contains('.') || val.contains("://")) && contains_host_boundary(&target, &val) {
            return true;
        }
    }
    false
}

/// First unreachable preflight host matching `item`, if any.
pub fn item_unreachable_host<'a>(report: &'a UpdatesReport, item: &UpdateItem) -> Option<&'a str> {
    let item_hp = item
        .extra
        .get("repo_url")
        .and_then(|v| v.as_str())
        .and_then(parsed_host_and_port);
    report
        .preflight
        .iter()
        .filter(|p| !p.reachable)
        .find(|p| {
            if let (Some(ref ihp), Some(ref php)) = (&item_hp, &parsed_host_and_port(&p.origin_url))
            {
                return ihp == php;
            }
            item_matches_repo_host(item, &p.host) || item_matches_repo_host(item, &p.origin_url)
        })
        .map(|p| p.host.as_str())
}

/// Extract unique lowercase APT repository hostnames referenced by HTTP/HTTPS URLs
/// inside an APT or PackageKit error message, preserving first-seen order.
pub fn extract_failed_apt_hosts(error_text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut hosts = Vec::new();
    for raw in error_text.split_whitespace() {
        let mut token = raw
            .trim_start_matches(['(', '[', '<', '\'', '"'])
            .trim_end_matches([')', '>', ',', ';', '.', '\'', '"']);
        while token.ends_with(']')
            && token.bytes().filter(|&b| b == b']').count()
                > token.bytes().filter(|&b| b == b'[').count()
        {
            token = &token[..token.len() - 1];
        }
        if !token.starts_with("http://") && !token.starts_with("https://") {
            continue;
        }
        if let Ok(url) = url::Url::parse(token) {
            if let Some(host) = url.host_str() {
                let lower = host.to_ascii_lowercase();
                if !lower.is_empty() && seen.insert(lower.clone()) {
                    hosts.push(lower);
                }
            }
        }
    }
    hosts
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct UpdatesReport {
    pub checked_ts: f64,
    pub sources: Vec<SourceResult>,
    pub reboot_required: bool,
    pub reboot_reasons: Vec<String>,
    pub preflight: Vec<RepoProbeResult>,
    pub fake: bool,
    #[serde(default)]
    pub metadata_refreshed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_refresh_note: Option<String>,
}

/// Maximum wait for a PackageKit `RefreshCache` transaction. Uses a shorter deadline when
/// APT repo preflight already flagged at least one unreachable origin so healthy repositories
/// still surface promptly.
pub fn pk_refresh_timeout(preflight: &[RepoProbeResult]) -> Duration {
    if preflight.iter().any(|p| !p.reachable) {
        PK_REFRESH_TIMEOUT_UNREACHABLE
    } else {
        PK_REFRESH_TIMEOUT_NORMAL
    }
}

/// Latest modification timestamp across APT cache, periodic stamp, and `/var/lib/apt/lists`
/// index files (skipping directories and internal `lock`, `partial`, and `auxfiles` entries).
pub fn latest_apt_lists_mtime(root: &Path) -> Option<f64> {
    let mut latest: Option<f64> = None;
    let mut consider = |path: &Path| {
        if let Ok(meta) = fs::metadata(path) {
            if let Ok(mod_t) = meta.modified() {
                if let Ok(dur) = mod_t.duration_since(UNIX_EPOCH) {
                    let secs = dur.as_secs_f64();
                    latest = Some(latest.map_or(secs, |cur| cur.max(secs)));
                }
            }
        }
    };
    consider(&root.join("var/cache/apt/pkgcache.bin"));
    consider(&root.join("var/lib/apt/periodic/update-success-stamp"));
    if let Ok(rd) = fs::read_dir(root.join("var/lib/apt/lists")) {
        for ent in rd.flatten() {
            let name = ent.file_name();
            if matches!(
                name.to_string_lossy().as_ref(),
                "lock" | "partial" | "auxfiles"
            ) {
                continue;
            }
            if let Ok(ft) = ent.file_type() {
                if ft.is_file() {
                    consider(&ent.path());
                }
            }
        }
    }
    latest
}

enum PkRefreshOutcome {
    Success,
    Error { detail: String },
    TimedOut,
    Unavailable(String),
}

async fn refresh_packagekit_cache(
    preflight: &[RepoProbeResult],
    interactive: bool,
) -> PkRefreshOutcome {
    let conn = match zbus::Connection::system().await {
        Ok(c) => c,
        Err(e) => return PkRefreshOutcome::Unavailable(format!("system bus unavailable: {e}")),
    };
    let pk = match zbus::Proxy::new(&conn, PK_BUS, PK_PATH, PK_BUS).await {
        Ok(p) => p,
        Err(e) => return PkRefreshOutcome::Unavailable(format!("PackageKit unavailable: {e}")),
    };
    let tx_path = match pk
        .call::<_, _, zbus::OwnedObjectPath>("CreateTransaction", &())
        .await
    {
        Ok(p) => p,
        Err(e) => {
            return PkRefreshOutcome::Unavailable(format!("PackageKit CreateTransaction: {e}"))
        }
    };
    let tx = match zbus::Proxy::new(&conn, PK_BUS, tx_path.as_str(), PK_TX_IFACE).await {
        Ok(t) => t,
        Err(e) => return PkRefreshOutcome::Unavailable(format!("PackageKit transaction: {e}")),
    };
    let hint = if interactive {
        "interactive=true"
    } else {
        "interactive=false"
    };
    let _ = tx.call::<_, _, ()>("SetHints", &(vec![hint],)).await;

    let mut err_stream = match tx.receive_signal("ErrorCode").await {
        Ok(s) => s,
        Err(e) => return PkRefreshOutcome::Unavailable(format!("PackageKit ErrorCode: {e}")),
    };
    let mut done_stream = match tx.receive_signal("Finished").await {
        Ok(s) => s,
        Err(e) => return PkRefreshOutcome::Unavailable(format!("PackageKit Finished: {e}")),
    };

    let flags = if interactive {
        zbus::proxy::MethodFlags::ALLOW_INTERACTIVE_AUTH
    } else {
        zbus::proxy::MethodFlags::empty()
    };
    if let Err(e) = tx
        .call_with_flags::<_, _, ()>("RefreshCache", flags, &(true,))
        .await
    {
        return PkRefreshOutcome::Error {
            detail: format!("PackageKit RefreshCache: {e}"),
        };
    }

    let sleep =
        tokio::time::sleep_until(tokio::time::Instant::now() + pk_refresh_timeout(preflight));
    tokio::pin!(sleep);
    let mut last_err: Option<String> = None;
    loop {
        tokio::select! {
            msg = err_stream.next() => {
                if let Some(msg) = msg {
                    if let Ok((_code, details)) = msg.body().deserialize::<(u32, String)>() {
                        let d = details.trim();
                        if !d.is_empty() {
                            last_err = Some(d.to_string());
                        }
                    }
                }
            }
            msg = done_stream.next() => {
                match msg {
                    Some(msg) => {
                        if let Ok((exit_code, _rt)) = msg.body().deserialize::<(u32, u32)>() {
                            if exit_code == PK_EXIT_SUCCESS {
                                return PkRefreshOutcome::Success;
                            }
                            return PkRefreshOutcome::Error {
                                detail: last_err.unwrap_or_else(|| {
                                    format!("PackageKit exit code {exit_code}")
                                }),
                            };
                        }
                        return PkRefreshOutcome::Error {
                            detail: last_err.unwrap_or_else(|| {
                                "PackageKit refresh finished with invalid status".into()
                            }),
                        };
                    }
                    None => {
                        return PkRefreshOutcome::Error {
                            detail: last_err.unwrap_or_else(|| {
                                "PackageKit Finished stream closed".into()
                            }),
                        };
                    }
                }
            }
            () = &mut sleep => {
                let _ = tx.call::<_, _, ()>("Cancel", &()).await;
                let _ = tokio::time::timeout(PK_REFRESH_CANCEL_GRACE, done_stream.next()).await;
                return PkRefreshOutcome::TimedOut;
            }
        }
    }
}

/// Unique unreachable repository hosts referenced by pending items in `report`.
pub fn excluded_unreachable_hosts(report: &UpdatesReport) -> Vec<String> {
    if report.preflight.iter().all(|r| r.reachable) {
        return Vec::new();
    }
    let mut hosts = BTreeSet::new();
    for item in report.items() {
        if let Some(host) = item_unreachable_host(report, item) {
            hosts.insert(host.to_string());
        }
    }
    hosts.into_iter().collect()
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

    pub fn security_count(&self) -> usize {
        self.items()
            .into_iter()
            .filter(|i| i.security && i.apply_method != "reboot" && !item_is_waiting(i))
            .count()
    }
}

pub fn updates_cache_path() -> PathBuf {
    cache_dir().join("updates.json")
}

pub fn read_updates_cache() -> Option<UpdatesReport> {
    let p = updates_cache_path();
    let txt = fs::read_to_string(p).ok()?;
    serde_json::from_str::<UpdatesReport>(&txt).ok()
}

pub fn write_updates_cache(report: &UpdatesReport) -> Result<()> {
    write_json_atomic(&updates_cache_path(), report, false)
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ApplySelection {
    pub excluded_ids: BTreeSet<String>,
    pub excluded_repos: BTreeSet<String>,
    pub skip_unreachable_repos: bool,
    pub dry_run: bool,
    #[serde(default)]
    pub install_with_deps_ids: BTreeSet<String>,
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
    report
        .items()
        .into_iter()
        .filter(|item| item.apply_method != "reboot" && !item_is_waiting(item))
        .filter(|item| !selection.excluded_ids.contains(&item.id))
        .filter(|item| {
            !selection
                .excluded_repos
                .iter()
                .any(|r| item_matches_repo_host(item, r))
        })
        .filter(|item| {
            !selection.skip_unreachable_repos || item_unreachable_host(report, item).is_none()
        })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateRunItem {
    pub id: String,
    pub source: String,
    pub name: String,
    #[serde(default)]
    pub old_version: Option<String>,
    #[serde(default)]
    pub new_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_version: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateRunRecord {
    #[serde(alias = "start")]
    pub started_ts: f64,
    #[serde(alias = "end")]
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
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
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
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .mode(0o600)
            .open(&self.path)?;
        f.write_all(&line)?;
        f.flush()?;
        Ok(())
    }

    fn read_lines_bounded(path: &Path) -> Vec<String> {
        let Ok(mut f) = OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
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

// ---------------------------------------------------------------------------
// Package classification & parsers (f532e93 parity)
// ---------------------------------------------------------------------------

const REBOOT_PKGS: [&str; 12] = [
    "libc6",
    "glibc",
    "systemd",
    "dbus",
    "dbus-broker",
    "linux-firmware",
    "kernel-firmware",
    "intel-microcode",
    "ucode-intel",
    "amd64-microcode",
    "amd-ucode",
    "udev",
];

pub fn classify_package_kind(name: &str) -> (&'static str, bool) {
    let low = name.to_ascii_lowercase();
    if low == "linux"
        || low.starts_with("linux-image")
        || low.starts_with("linux-headers")
        || low.starts_with("linux-modules")
        || low.starts_with("linux-generic")
        || low.starts_with("linux-signed")
        || low.starts_with("linux-tools")
        || low.starts_with("linux-hwe")
        || low.starts_with("linux-lowlatency")
        || low.starts_with("linux-oem")
        || matches!(low.as_str(), "linux-lts" | "linux-zen" | "linux-hardened")
        || low == "kernel"
        || (low.starts_with("kernel-") && !low.starts_with("kernel-firmware"))
        || low.contains("liquorix")
        || low.contains("xanmod")
    {
        return ("kernel", true);
    }
    if low.contains("nvidia") {
        return ("driver", true);
    }
    if REBOOT_PKGS.contains(&low.as_str()) || low.starts_with("libnvidia") {
        return ("system", true);
    }
    ("package", false)
}

#[derive(Debug, Clone, Default)]
pub struct AptBlockerFacts {
    pub kept_back: bool,
    pub dpkg_hold: bool,
    pub phased_pct: Option<u32>,
    pub new_packages: Vec<String>,
    pub held_involved: Vec<String>,
    pub removals: Vec<String>,
    pub broken: bool,
}

pub fn classify_apt_blocker(name: &str, f: &AptBlockerFacts) -> Option<serde_json::Value> {
    if !f.kept_back {
        return None;
    }
    let join_names = |xs: &[String]| -> String {
        if xs.len() <= 6 {
            xs.join(", ")
        } else {
            format!("{} and {} more", xs[..6].join(", "), xs.len() - 6)
        }
    };
    let nv = name.contains("nvidia");
    let nv_note = " NVIDIA driver packages: updating while the old kernel module is loaded breaks CUDA and nvidia-smi until restart.";

    if f.dpkg_hold {
        let mut reason = format!(
            "You put {name} on hold (apt-mark hold), so apt, PackageKit and GNOME Software leave it at the installed version."
        );
        if !f.new_packages.is_empty() {
            reason.push_str(&format!(
                " Updating it would also install {}.",
                join_names(&f.new_packages)
            ));
        }
        if !f.held_involved.is_empty() {
            reason.push_str(&format!(
                " It also needs held {}.",
                join_names(&f.held_involved)
            ));
        }
        if nv {
            reason.push_str(nv_note);
        }
        let mut unhold = vec![name.to_string()];
        unhold.extend(f.held_involved.clone());
        return Some(serde_json::json!({
            "blocker": "held",
            "title": "Held by you",
            "reason": reason,
            "command": format!("sudo apt-mark unhold {} && sudo apt full-upgrade", unhold.join(" ")),
            "fixable": false,
        }));
    }
    if !f.held_involved.is_empty() {
        let mut reason = format!(
            "It needs a newer {}, which you hold (apt-mark hold); apt will not change a held package.",
            join_names(&f.held_involved)
        );
        if nv || f.held_involved.iter().any(|h| h.contains("nvidia")) {
            reason.push_str(nv_note);
        }
        return Some(serde_json::json!({
            "blocker": "held-dependency",
            "title": "Blocked by a hold",
            "reason": reason,
            "command": format!("sudo apt-mark unhold {} && sudo apt full-upgrade", f.held_involved.join(" ")),
            "fixable": false,
        }));
    }
    if !f.removals.is_empty() {
        return Some(serde_json::json!({
            "blocker": "conflict",
            "title": "Would remove packages",
            "reason": format!(
                "Installing it would remove {}. Asusius never removes packages; review this in a terminal.",
                join_names(&f.removals)
            ),
            "command": "sudo apt full-upgrade",
            "fixable": false,
        }));
    }
    if let Some(pct) = f.phased_pct {
        if pct < 100 {
            return Some(serde_json::json!({
                "blocker": "phased",
                "title": "Phased rollout",
                "reason": format!(
                    "Ubuntu is releasing this version gradually ({pct} % of machines so far). It installs automatically when this laptop's turn comes."
                ),
                "command": "sudo apt -o APT::Get::Always-Include-Phased-Updates=true full-upgrade",
                "fixable": false,
            }));
        }
    }
    if f.broken {
        return Some(serde_json::json!({
            "blocker": "conflict",
            "title": "Would remove packages",
            "reason": "apt cannot find a consistent way to install it (dependency conflict).",
            "command": "sudo apt full-upgrade",
            "fixable": false,
        }));
    }
    if !f.new_packages.is_empty() {
        return Some(serde_json::json!({
            "blocker": "needs-new",
            "title": "Needs new packages",
            "reason": format!(
                "It needs packages that are not installed yet: {}. A safe upgrade stays behind until those are installed.",
                join_names(&f.new_packages)
            ),
            "command": "sudo apt full-upgrade",
            "fixable": true,
        }));
    }
    Some(serde_json::json!({
        "blocker": "unknown",
        "title": "Kept back by apt",
        "reason": "apt keeps it back without a specific reason reported here.",
        "command": "sudo apt full-upgrade",
        "fixable": false,
    }))
}

pub fn parse_dpkg_holds(status_text: &str) -> BTreeSet<String> {
    let mut held = BTreeSet::new();
    let mut cur_pkg: Option<String> = None;
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("Package: ") {
            cur_pkg = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("Status: ") {
            if let Some(ref pkg) = cur_pkg {
                let mut cols = rest.split_whitespace();
                if cols.next() == Some("hold") {
                    held.insert(pkg.clone());
                }
            }
        } else if line.trim().is_empty() {
            cur_pkg = None;
        }
    }
    held
}

/// Stream `/var/lib/dpkg/status` with a single reusable line buffer to collect held packages
/// without loading the entire multi-megabyte status file into heap memory.
pub fn parse_dpkg_holds_file(path: &Path) -> BTreeSet<String> {
    use std::io::BufRead;
    let mut held = BTreeSet::new();
    let Ok(file) = fs::File::open(path) else {
        return held;
    };
    let mut reader = std::io::BufReader::with_capacity(32 * 1024, file);
    let mut line = String::with_capacity(256);
    let mut cur_pkg: Option<String> = None;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if let Some(rest) = line.strip_prefix("Package: ") {
            cur_pkg = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("Status: ") {
            if let Some(ref pkg) = cur_pkg {
                if rest.split_whitespace().next() == Some("hold") {
                    held.insert(pkg.clone());
                }
            }
        } else if line.trim().is_empty() {
            cur_pkg = None;
        }
    }
    held
}

/// Split an APT package token (possibly multiarch-qualified like `libc6:i386`)
/// into `(base_name, arch)`. Never doubles an arch suffix.
pub fn split_apt_pkg_arch(raw_name: &str, fallback_arch: Option<&str>) -> (String, String) {
    let trimmed = raw_name.trim();
    if let Some((base, suffix)) = trimmed.rsplit_once(':') {
        if !base.is_empty() && !suffix.is_empty() {
            return (base.to_string(), suffix.to_string());
        }
    }
    let arch = fallback_arch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("amd64")
        .to_string();
    (trimmed.to_string(), arch)
}

/// Canonical APT item ID (`apt:<base_name>:<arch>`), fixing legacy doubled `:i386:i386` IDs.
pub fn canonical_apt_item_id(name_or_id: &str, arch: Option<&str>) -> String {
    let stripped = name_or_id.strip_prefix("apt:").unwrap_or(name_or_id);
    if let Some((pkg_part, tail)) = stripped.rsplit_once(':') {
        if pkg_part.contains(':') {
            // Legacy doubled ID such as `libc6:i386:i386` -> `apt:libc6:i386`
            let (base, a) = split_apt_pkg_arch(pkg_part, Some(tail));
            return format!("apt:{base}:{a}");
        }
        return format!("apt:{pkg_part}:{tail}");
    }
    let (base, a) = split_apt_pkg_arch(stripped, arch);
    format!("apt:{base}:{a}")
}

/// Parse `dpkg --audit` output into sorted unique unconfigured / half-configured package names.
pub fn parse_dpkg_audit(text: &str) -> Vec<String> {
    let mut pkgs = BTreeSet::new();
    for line in text.lines() {
        if !(line.starts_with(' ') || line.starts_with('\t')) {
            continue;
        }
        let trimmed = line.trim();
        let Some(tok) = trimmed.split_whitespace().next() else {
            continue;
        };
        if !tok.is_empty()
            && tok
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b':'))
            && tok.bytes().any(|b| b.is_ascii_alphanumeric())
        {
            pkgs.insert(tok.to_string());
        }
    }
    pkgs.into_iter().collect()
}

/// Extract package names listed in `Conf <pkg> ...` lines of `apt-get -s` output that have
/// no corresponding `Inst <pkg> ...` line (i.e., leftover unconfigured/half-configured state).
pub fn parse_apt_unconfigured(sim_text: &str) -> Vec<String> {
    let mut inst = BTreeSet::new();
    let mut conf = BTreeSet::new();
    for line in sim_text.lines() {
        if let Some(rest) = line.strip_prefix("Inst ") {
            if let Some(tok) = rest.split_whitespace().next() {
                inst.insert(tok.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("Conf ") {
            if let Some(tok) = rest.split_whitespace().next() {
                conf.insert(tok.to_string());
            }
        }
    }
    conf.into_iter().filter(|pkg| !inst.contains(pkg)).collect()
}

/// Match PackageKit `name;version;arch;data` IDs against selected APT `UpdateItem`s using
/// `(base_name, arch)` so multiarch `:i386` and native `:amd64` packages are resolved accurately.
pub fn classify_packagekit_pkg_ids(
    pk_pkg_ids: &[String],
    items: &[&UpdateItem],
    install_with_deps_ids: &BTreeSet<String>,
) -> (Vec<String>, Vec<String>) {
    let mut update_ids = Vec::new();
    let mut install_ids = Vec::new();
    let mut seen_u = BTreeSet::new();
    let mut seen_i = BTreeSet::new();

    for pkg_id in pk_pkg_ids {
        let mut parts = pkg_id.split(';');
        let pk_name = parts.next().unwrap_or("");
        let _pk_ver = parts.next().unwrap_or("");
        let pk_arch = parts.next().unwrap_or("");
        if pk_name.is_empty() {
            continue;
        }
        let matched = items.iter().find(|it| {
            let (base, item_arch) = if it.source == "apt" {
                let item_arch_hint = it.extra.get("arch").and_then(|v| v.as_str());
                split_apt_pkg_arch(&it.name, item_arch_hint)
            } else {
                let b = it
                    .extra
                    .get("pkg_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&it.name);
                let a = it.extra.get("arch").and_then(|v| v.as_str()).unwrap_or("");
                (b.to_string(), a.to_string())
            };
            base == pk_name && (item_arch.is_empty() || pk_arch.is_empty() || pk_arch == item_arch)
        });
        if let Some(it) = matched {
            let use_install =
                install_with_deps_ids.contains(&it.id) || it.apply_method == "packagekit-deps";
            if use_install {
                if seen_i.insert(pkg_id.clone()) {
                    install_ids.push(pkg_id.clone());
                }
            } else if seen_u.insert(pkg_id.clone()) {
                update_ids.push(pkg_id.clone());
            }
        }
    }
    (update_ids, install_ids)
}

/// Return a copy of `report` with items confirmed installed/restarted in `rec` removed,
/// used as a safe fallback if a post-apply non-networked re-check fails.
pub fn prune_installed_from_report(report: &UpdatesReport, rec: &UpdateRunRecord) -> UpdatesReport {
    let done_ids: BTreeSet<String> = rec
        .items
        .iter()
        .filter(|i| matches!(i.status.as_str(), "installed" | "restart"))
        .map(|i| {
            if i.source == "apt" {
                canonical_apt_item_id(&i.id, None)
            } else {
                i.id.clone()
            }
        })
        .collect();
    if done_ids.is_empty() {
        return report.clone();
    }
    let mut out = report.clone();
    for src in &mut out.sources {
        src.items.retain(|it| {
            let key = if it.source == "apt" {
                canonical_apt_item_id(&it.id, it.extra.get("arch").and_then(|v| v.as_str()))
            } else {
                it.id.clone()
            };
            !done_ids.contains(&key)
        });
    }
    if rec.reboot_required {
        out.reboot_required = true;
        if out.reboot_reasons.is_empty() {
            let reasons: Vec<String> = rec
                .items
                .iter()
                .filter(|i| i.status == "restart")
                .map(|i| i.name.clone())
                .collect();
            if !reasons.is_empty() {
                out.reboot_reasons = reasons;
            }
        }
    }
    out
}

/// Parse `apt-get -s -o Debug::NoLocking=1 dist-upgrade` output into candidate `UpdateItem`s.
pub fn parse_apt_sim_output(
    sim_text: &str,
    holds: &BTreeSet<String>,
    safe_upgrade_names: Option<&BTreeSet<String>>,
) -> Vec<UpdateItem> {
    let mut items = Vec::new();
    let mut inst_names = BTreeSet::new();
    let mut kept_back = BTreeSet::new();
    let mut deferred_phasing = BTreeSet::new();
    let mut removals = Vec::new();
    let mut remv_pkgs = BTreeSet::new();
    let mut in_kept = false;
    let mut in_deferred = false;
    let mut in_new = false;
    let mut in_removed = false;
    let mut new_pkgs = Vec::new();

    for line in sim_text.lines() {
        let trimmed = line.trim();
        if line.starts_with("The following packages have been kept back:") {
            in_kept = true;
            in_deferred = false;
            in_new = false;
            in_removed = false;
            continue;
        }
        if line.starts_with("The following upgrades have been deferred due to phasing:") {
            in_deferred = true;
            in_kept = false;
            in_new = false;
            in_removed = false;
            continue;
        }
        if line.starts_with("The following NEW packages will be installed:") {
            in_new = true;
            in_kept = false;
            in_deferred = false;
            in_removed = false;
            continue;
        }
        if line.starts_with("The following packages will be REMOVED:") {
            in_removed = true;
            in_kept = false;
            in_deferred = false;
            in_new = false;
            continue;
        }
        if in_kept {
            if line.starts_with(' ') || line.starts_with('\t') {
                for tok in trimmed.split_whitespace() {
                    kept_back.insert(tok.to_string());
                }
                continue;
            }
            in_kept = false;
        }
        if in_deferred {
            if line.starts_with(' ') || line.starts_with('\t') {
                for tok in trimmed.split_whitespace() {
                    deferred_phasing.insert(tok.to_string());
                }
                continue;
            }
            in_deferred = false;
        }
        if in_new {
            if line.starts_with(' ') || line.starts_with('\t') {
                for tok in trimmed.split_whitespace() {
                    new_pkgs.push(tok.to_string());
                }
                continue;
            }
            in_new = false;
        }
        if in_removed {
            if line.starts_with(' ') || line.starts_with('\t') {
                for tok in trimmed.split_whitespace() {
                    let clean = tok.trim_end_matches('*').to_string();
                    remv_pkgs.insert(clean.clone());
                    removals.push(clean);
                }
                continue;
            }
            in_removed = false;
        }
        if let Some(rest) = line.strip_prefix("Remv ") {
            if let Some(pkg) = rest.split_whitespace().next() {
                let clean = pkg.trim_end_matches('*').to_string();
                remv_pkgs.insert(clean.clone());
                if !removals.contains(&clean) {
                    removals.push(clean);
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("Inst ") {
            if let Some(item) = parse_apt_inst_line(rest, holds, safe_upgrade_names, &new_pkgs) {
                let (base, _) =
                    split_apt_pkg_arch(&item.name, item.extra.get("arch").and_then(|v| v.as_str()));
                inst_names.insert(item.name.clone());
                inst_names.insert(base);
                items.push(item);
            }
        }
    }
    for item in &mut items {
        let (base, _) =
            split_apt_pkg_arch(&item.name, item.extra.get("arch").and_then(|v| v.as_str()));
        if deferred_phasing.contains(&item.name) || deferred_phasing.contains(&base) {
            item.extra.insert("held".into(), serde_json::json!(true));
            item.extra.insert("phased".into(), serde_json::json!(true));
        } else if !removals.is_empty()
            && (remv_pkgs.contains(&item.name)
                || remv_pkgs.contains(&base)
                || safe_upgrade_names
                    .is_some_and(|s| !s.contains(&item.name) && !s.contains(&base)))
        {
            let facts = AptBlockerFacts {
                kept_back: true,
                removals: removals.clone(),
                ..Default::default()
            };
            if let Some(bl) = classify_apt_blocker(&base, &facts) {
                item.extra.insert(
                    "blocker".into(),
                    serde_json::to_value(bl).unwrap_or_default(),
                );
            }
            item.extra.insert("held".into(), serde_json::json!(true));
        } else if kept_back.contains(&item.name)
            || kept_back.contains(&base)
            || holds.contains(&item.name)
            || holds.contains(&base)
        {
            item.extra.insert("held".into(), serde_json::json!(true));
        }
    }
    // Surface kept-back and deferred-phasing packages that have no `Inst ` line as waiting items
    // so users see accurate visibility without inflating actionable update counts.
    let mut waiting_names = BTreeSet::new();
    for pkg in deferred_phasing.iter().chain(kept_back.iter()) {
        let (base, arch) = split_apt_pkg_arch(pkg, None);
        if inst_names.contains(pkg)
            || inst_names.contains(&base)
            || !waiting_names.insert(pkg.clone())
        {
            continue;
        }
        let is_phased = deferred_phasing.contains(pkg) || deferred_phasing.contains(&base);
        let is_hold = holds.contains(pkg) || holds.contains(&base);
        let (kind, needs_reboot) = classify_package_kind(&base);
        let mut extra = BTreeMap::new();
        extra.insert("arch".into(), serde_json::json!(arch));
        extra.insert("pkg_name".into(), serde_json::json!(base));
        extra.insert("held".into(), serde_json::json!(true));
        if is_phased {
            extra.insert("phased".into(), serde_json::json!(true));
        }
        let facts = AptBlockerFacts {
            kept_back: true,
            dpkg_hold: is_hold,
            phased_pct: is_phased.then_some(0),
            ..Default::default()
        };
        if let Some(bl) = classify_apt_blocker(&base, &facts) {
            extra.insert("blocker".into(), bl);
        }
        items.push(UpdateItem {
            id: format!("apt:{base}:{arch}"),
            source: "apt".into(),
            name: pkg.clone(),
            current: None,
            available: None,
            size: None,
            security: false,
            description: String::new(),
            needs_reboot,
            apply_method: "none".into(),
            kind: kind.into(),
            extra,
        });
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    items
}

fn parse_apt_inst_line(
    rest: &str,
    holds: &BTreeSet<String>,
    safe_upgrade_names: Option<&BTreeSet<String>>,
    new_pkgs_hint: &[String],
) -> Option<UpdateItem> {
    // Examples:
    //   openssl [3.0.13-0ubuntu3.4] (3.0.13-0ubuntu3.5 Ubuntu:24.04/noble-security [amd64])
    //   libc6:i386 [2.39-0ubuntu8.13] (2.39-0ubuntu8.14 Ubuntu:24.04/noble-updates [i386])
    //   foo (1.2-1 Ubuntu:24.04/noble [all])
    let mut parts = rest.splitn(2, ' ');
    let name = parts.next()?.trim().to_string();
    let tail = parts.next()?.trim();
    if name.is_empty() {
        return None;
    }

    let mut current: Option<String> = None;
    let after_cur = if let Some(stripped) = tail.strip_prefix('[') {
        let end = stripped.find(']')?;
        current = Some(stripped[..end].trim().to_string());
        stripped[end + 1..].trim()
    } else {
        tail
    };

    let paren_start = after_cur.find('(')?;
    let paren_end = after_cur.rfind(')')?;
    if paren_end <= paren_start {
        return None;
    }
    let inside = after_cur[paren_start + 1..paren_end].trim();
    // inside: "<available> <origin> [<arch>]"
    let mut arch = "amd64".to_string();
    let before_arch = if let (Some(lb), Some(rb)) = (inside.rfind('['), inside.rfind(']')) {
        if rb > lb {
            arch = inside[lb + 1..rb].trim().to_string();
            inside[..lb].trim()
        } else {
            inside
        }
    } else {
        inside
    };
    let mut av_orig = before_arch.splitn(2, char::is_whitespace);
    let available = av_orig.next()?.trim().to_string();
    let origin = av_orig.next().unwrap_or("").trim().to_string();
    let security = origin.to_ascii_lowercase().contains("security");
    let (base_name, norm_arch) = split_apt_pkg_arch(&name, Some(&arch));
    let (kind, needs_reboot) = classify_package_kind(&base_name);

    let is_hold = holds.contains(&name) || holds.contains(&base_name);
    let not_in_safe =
        safe_upgrade_names.is_some_and(|s| !s.contains(&name) && !s.contains(&base_name));
    let kept_back = is_hold || (current.is_some() && not_in_safe);
    let mut extra = BTreeMap::new();
    extra.insert("arch".into(), serde_json::json!(norm_arch));
    extra.insert("pkg_name".into(), serde_json::json!(base_name));
    if !origin.is_empty() {
        extra.insert("origin".into(), serde_json::json!(origin));
    }
    if is_hold {
        extra.insert("held".into(), serde_json::json!(true));
    }
    if kept_back {
        let facts = AptBlockerFacts {
            kept_back: true,
            dpkg_hold: is_hold,
            new_packages: if not_in_safe {
                new_pkgs_hint.to_vec()
            } else {
                Vec::new()
            },
            ..Default::default()
        };
        if let Some(bl) = classify_apt_blocker(&base_name, &facts) {
            extra.insert("blocker".into(), bl);
        }
    }

    // If current is None and package wasn't installed, it's a new dependency; skip as standalone update
    current.as_ref()?;

    Some(UpdateItem {
        id: format!("apt:{base_name}:{norm_arch}"),
        source: "apt".into(),
        name,
        current,
        available: Some(available),
        size: None,
        security,
        description: String::new(),
        needs_reboot,
        apply_method: if not_in_safe && !is_hold {
            "packagekit-deps".into()
        } else {
            "packagekit".into()
        },
        kind: kind.into(),
        extra,
    })
}

pub fn parse_apt_policy_phased(policy_text: &str) -> HashMap<String, u32> {
    let mut out = HashMap::new();
    let mut cur_pkg: Option<String> = None;
    for line in policy_text.lines() {
        if !line.starts_with(' ') && line.ends_with(':') {
            cur_pkg = Some(line.trim_end_matches(':').trim().to_string());
        } else if let Some(ref pkg) = cur_pkg {
            if let Some(idx) = line.find("phased ") {
                let tail = &line[idx + 7..];
                let num_s: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(pct) = num_s.parse::<u32>() {
                    out.insert(pkg.clone(), pct);
                }
            }
        }
    }
    out
}

/// Extract candidate `(repo_url, repo_host)` pairs per package from `apt-cache policy`.
pub fn parse_apt_policy_origins(policy_text: &str) -> HashMap<String, (String, String)> {
    let mut out = HashMap::new();
    let mut cur_pkg: Option<String> = None;
    let mut candidate: Option<String> = None;
    let mut in_version_table = false;
    let mut in_candidate_ver = false;

    for line in policy_text.lines() {
        if !line.starts_with(' ') && line.ends_with(':') {
            let pkg = line.trim_end_matches(':').trim().to_string();
            cur_pkg = (!pkg.is_empty()).then_some(pkg);
            candidate = None;
            in_version_table = false;
            in_candidate_ver = false;
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || cur_pkg.is_none() {
            continue;
        }
        if let Some(cand) = trimmed.strip_prefix("Candidate:") {
            let v = cand.trim();
            candidate = (!v.is_empty() && v != "(none)").then(|| v.to_string());
            in_candidate_ver = false;
            continue;
        }
        if trimmed == "Version table:" {
            in_version_table = true;
            in_candidate_ver = false;
            continue;
        }
        if !in_version_table {
            continue;
        }

        let after_star = trimmed.strip_prefix("***").unwrap_or(trimmed).trim();
        let mut parts = after_star.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        let Some(second) = parts.next() else {
            continue;
        };

        // Origin rows look like `<priority:i32> <url_or_status_path> ...`
        if first.parse::<i32>().is_ok()
            && (second.starts_with("http://")
                || second.starts_with("https://")
                || second.starts_with('/'))
        {
            if in_candidate_ver && (second.starts_with("http://") || second.starts_with("https://"))
            {
                if let Some(ref pkg) = cur_pkg {
                    if !out.contains_key(pkg) {
                        if let Ok(url) = url::Url::parse(second) {
                            if let Some(host) = url.host_str() {
                                let clean_url = second.trim_end_matches('/').to_string();
                                out.insert(pkg.clone(), (clean_url, host.to_ascii_lowercase()));
                            }
                        }
                    }
                }
            }
        } else if second.parse::<i32>().is_ok() {
            // Version header row: `<version> <priority> ...`
            in_candidate_ver = candidate.as_deref() == Some(first);
        }
    }
    out
}

/// Extract `(installed, candidate)` version pairs per package from `apt-cache policy`.
pub fn parse_apt_policy_versions(
    policy_text: &str,
) -> HashMap<String, (Option<String>, Option<String>)> {
    let mut out = HashMap::new();
    let mut cur_pkg: Option<String> = None;
    let mut installed: Option<String> = None;
    let mut candidate: Option<String> = None;

    for line in policy_text.lines() {
        if !line.starts_with(' ') && line.ends_with(':') {
            if let Some(prev) = cur_pkg.take() {
                if installed.is_some() || candidate.is_some() {
                    out.insert(prev, (installed.take(), candidate.take()));
                }
            }
            let pkg = line.trim_end_matches(':').trim().to_string();
            cur_pkg = (!pkg.is_empty()).then_some(pkg);
            installed = None;
            candidate = None;
            continue;
        }
        let trimmed = line.trim();
        if let Some(v) = trimmed.strip_prefix("Installed:") {
            let s = v.trim();
            installed = (!s.is_empty() && s != "(none)").then(|| s.to_string());
        } else if let Some(v) = trimmed.strip_prefix("Candidate:") {
            let s = v.trim();
            candidate = (!s.is_empty() && s != "(none)").then(|| s.to_string());
        }
    }
    if let Some(prev) = cur_pkg {
        if installed.is_some() || candidate.is_some() {
            out.insert(prev, (installed, candidate));
        }
    }
    out
}

/// Apply `apt-cache policy` metadata (versions, repo URL/host, and phasing blockers only when held/deferred).
pub fn annotate_apt_items_from_policy(items: &mut [UpdateItem], policy_text: &str) {
    let phased = parse_apt_policy_phased(policy_text);
    let origins = parse_apt_policy_origins(policy_text);
    let versions = parse_apt_policy_versions(policy_text);
    for it in items {
        let (base, _) = split_apt_pkg_arch(&it.name, it.extra.get("arch").and_then(|v| v.as_str()));
        if let Some((inst, cand)) = versions.get(&it.name).or_else(|| versions.get(&base)) {
            if it.current.is_none() {
                it.current = inst.clone();
            }
            if it.available.is_none() {
                it.available = cand.clone();
            }
        }
        if let Some((repo_url, repo_host)) = origins.get(&it.name).or_else(|| origins.get(&base)) {
            it.extra
                .insert("repo_url".into(), serde_json::json!(repo_url));
            it.extra
                .insert("repo_host".into(), serde_json::json!(repo_host));
        }
        if let Some(&pct) = phased.get(&it.name).or_else(|| phased.get(&base)) {
            it.extra.insert("phased_pct".into(), serde_json::json!(pct));
            let is_held = it
                .extra
                .get("held")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if is_held && pct < 100 {
                it.extra.insert("phased".into(), serde_json::json!(true));
                if !it.extra.contains_key("blocker") {
                    if let Some(bl) = classify_apt_blocker(
                        &base,
                        &AptBlockerFacts {
                            kept_back: true,
                            phased_pct: Some(pct),
                            ..Default::default()
                        },
                    ) {
                        it.extra.insert("blocker".into(), bl);
                    }
                }
            }
        }
    }
}

pub fn parse_flatpak_size(text: &str) -> Option<u64> {
    let norm = text.trim().replace('\u{00a0}', " ").replace(',', ".");
    if norm.is_empty() {
        return None;
    }
    let mut parts = norm.split_whitespace();
    let val: f64 = parts.next()?.parse().ok()?;
    let unit = parts.next().unwrap_or("b").to_ascii_lowercase();
    let mult = match unit.as_str() {
        "b" | "bytes" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "kib" => 1024.0,
        "mib" => 1024.0 * 1024.0,
        "gib" => 1024.0 * 1024.0 * 1024.0,
        _ => 1.0,
    };
    Some((val * mult).round().max(0.0) as u64)
}

pub fn parse_flatpak_list(text: &str) -> HashMap<(String, String, String), String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() >= 5 {
            out.insert(
                (f[0].to_string(), f[2].to_string(), f[4].to_string()),
                f[1].to_string(),
            );
        }
    }
    out
}

pub fn parse_flatpak_remote_ls(
    text: &str,
    installation: &str,
    installed: &HashMap<(String, String, String), String>,
) -> Vec<UpdateItem> {
    let mut out = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 5 || f[0].is_empty() || f[0].eq_ignore_ascii_case("application id") {
            continue;
        }
        let app = f[0].trim();
        let ver = f[1].trim();
        let branch = f[2].trim();
        let arch = f[3].trim();
        let origin = f[4].trim();
        let size = f.get(5).and_then(|s| parse_flatpak_size(s));
        let runtime = app.contains(".Platform")
            || app.contains(".Sdk")
            || (app.matches('.').count() >= 3
                && [
                    ".GL.",
                    ".VAAPI.",
                    ".Locale",
                    ".Debug",
                    ".codecs",
                    ".Extension",
                ]
                .iter()
                .any(|m| app.contains(m)));
        let mut extra = BTreeMap::new();
        extra.insert("installation".into(), serde_json::json!(installation));
        extra.insert("branch".into(), serde_json::json!(branch));
        extra.insert("arch".into(), serde_json::json!(arch));
        extra.insert("origin".into(), serde_json::json!(origin));
        extra.insert(
            "ref".into(),
            serde_json::json!(format!("{app}/{arch}/{branch}")),
        );
        let cur = installed
            .get(&(
                app.to_string(),
                branch.to_string(),
                installation.to_string(),
            ))
            .filter(|s| !s.is_empty())
            .cloned();
        out.push(UpdateItem {
            id: format!("flatpak:{installation}:{app}/{arch}/{branch}"),
            source: "flatpak".into(),
            name: app.to_string(),
            current: cur,
            available: (!ver.is_empty()).then(|| ver.to_string()),
            size,
            security: false,
            description: if installation == "user" {
                format!("{origin} · {branch} · per-user")
            } else {
                format!("{origin} · {branch}")
            },
            needs_reboot: false,
            apply_method: format!("flatpak-{installation}"),
            kind: if runtime { "runtime" } else { "app" }.into(),
            extra,
        });
    }
    out
}

/// Validate that a fwupd `DeviceId` is non-empty, bounded, and safe as a CLI argument.
pub fn validate_fwupd_device_id(id: &str) -> Result<&str> {
    if id.chars().any(|c| c.is_control()) {
        return Err(AsusiusError::Validation(
            "Refresh to identify this device.".into(),
        ));
    }
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('-')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(AsusiusError::Validation(
            "Refresh to identify this device.".into(),
        ));
    }
    Ok(trimmed)
}

/// Validate a firmware `UpdateItem` against its owning `UpdatesReport` right before launch.
pub fn validate_fwupd_launch_target(item: &UpdateItem, report: &UpdatesReport) -> Result<String> {
    if item.apply_method != "fwupd"
        || item
            .extra
            .get("invalid_device_id")
            .and_then(|v| v.as_bool())
            == Some(true)
    {
        return Err(AsusiusError::Validation(
            "Refresh to identify this device.".into(),
        ));
    }
    let raw_id = item
        .extra
        .get("device_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let dev_id = validate_fwupd_device_id(raw_id)?;
    if item.id != format!("fwupd:{dev_id}") {
        return Err(AsusiusError::Validation(
            "Refresh to identify this device.".into(),
        ));
    }
    let matching_count = report
        .items()
        .into_iter()
        .filter(|other| {
            other.source == "fwupd"
                && other.apply_method == "fwupd"
                && other
                    .extra
                    .get("device_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    == Some(dev_id)
        })
        .count();
    if matching_count != 1 {
        return Err(AsusiusError::Validation(
            "Refresh to identify this device.".into(),
        ));
    }
    Ok(dev_id.to_string())
}

/// Verify fresh AC and battery prerequisites immediately before launching `fwupdmgr`.
pub fn check_firmware_power_prereq(
    sysfs: &crate::sysfs::SysfsBackend,
    item: &UpdateItem,
) -> Result<()> {
    let require_ac = item
        .extra
        .get("require_ac")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
        || item.extra.get("bios").and_then(|v| v.as_bool()) == Some(true)
        || item.extra.get("ec").and_then(|v| v.as_bool()) == Some(true);
    if require_ac {
        match sysfs.on_ac() {
            Some(true) => {}
            Some(false) => {
                return Err(AsusiusError::Validation(
                    "Connect the charger first: firmware is only installed on AC power.".into(),
                ));
            }
            None => {
                return Err(AsusiusError::Validation(
                    "Waiting for power information".into(),
                ));
            }
        }
    }
    let min_pct_opt = item
        .extra
        .get("min_battery_pct")
        .and_then(|v| v.as_u64())
        .map(|v| v.min(100) as u8);
    if sysfs.battery_dir().is_some() || min_pct_opt.is_some() {
        let min_pct = min_pct_opt.unwrap_or(30);
        let (bat_pct, _, _) = sysfs.read_battery_snapshot();
        match bat_pct {
            Some(pct) if pct < min_pct => {
                return Err(AsusiusError::Validation(format!(
                    "The battery is at {pct}%. Let it charge above {min_pct}% before updating firmware."
                )));
            }
            Some(_) => {}
            None => {
                return Err(AsusiusError::Validation(
                    "Waiting for power information".into(),
                ));
            }
        }
    }
    Ok(())
}

pub fn parse_fwupd_json(json_text: &str) -> Result<Vec<UpdateItem>> {
    let doc: serde_json::Value = serde_json::from_str(json_text)
        .map_err(|e| AsusiusError::Backend(format!("fwupdmgr JSON: {e}")))?;
    let mut out = Vec::new();
    let Some(devs) = doc.get("Devices").and_then(|v| v.as_array()) else {
        return Ok(out);
    };
    let mut id_counts: HashMap<String, usize> = HashMap::new();
    for dev in devs {
        if dev
            .get("Releases")
            .and_then(|v| v.as_array())
            .is_none_or(|r| r.is_empty())
        {
            continue;
        }
        let raw_id = dev.get("DeviceId").and_then(|v| v.as_str()).unwrap_or("");
        if let Ok(valid) = validate_fwupd_device_id(raw_id) {
            *id_counts.entry(valid.to_string()).or_insert(0) += 1;
        }
    }

    for (idx, dev) in devs.iter().enumerate() {
        let dev_id = dev
            .get("DeviceId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let valid_unique_id = validate_fwupd_device_id(dev_id)
            .ok()
            .filter(|id| id_counts.get(*id).copied().unwrap_or(0) == 1)
            .map(ToString::to_string);
        let dev_name = dev
            .get("Name")
            .and_then(|v| v.as_str())
            .unwrap_or("Firmware device")
            .trim();
        let cur_ver = dev
            .get("Version")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let Some(releases) = dev.get("Releases").and_then(|v| v.as_array()) else {
            continue;
        };
        let Some(rel) = releases.first() else {
            continue;
        };
        let avail_ver = rel
            .get("Version")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let summary = rel
            .get("Summary")
            .or_else(|| rel.get("Description"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let size = rel.get("Size").and_then(|v| v.as_u64()).filter(|&n| n > 0);
        let urgency = rel
            .get("Urgency")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let dev_flags = dev
            .get("Flags")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str());
        let rel_flags = rel
            .get("Flags")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str());
        let flags_str = dev_flags.chain(rel_flags).collect::<Vec<_>>().join(",");
        let is_bios = dev_name.to_ascii_lowercase().contains("bios")
            || dev_name.to_ascii_lowercase().contains("uefi")
            || dev_name.to_ascii_lowercase().contains("system firmware");
        let is_ec = dev_name
            .to_ascii_lowercase()
            .contains("embedded controller");
        let needs_reboot = flags_str.contains("needs-reboot") || is_bios || is_ec;

        let mut extra = BTreeMap::new();
        extra.insert("device_id".into(), serde_json::json!(dev_id));
        if is_bios {
            extra.insert("bios".into(), serde_json::json!(true));
        }
        if is_ec {
            extra.insert("ec".into(), serde_json::json!(true));
        }
        if is_bios || is_ec || flags_str.contains("require-ac") {
            extra.insert("require_ac".into(), serde_json::json!(true));
            extra.insert("min_battery_pct".into(), serde_json::json!(30));
        }
        if let Some(notes) = rel.get("Description").and_then(|v| v.as_str()) {
            extra.insert("release_notes".into(), serde_json::json!(notes));
        }
        if let Some(uri) = rel.get("Uri").and_then(|v| v.as_str()) {
            extra.insert("origin".into(), serde_json::json!(uri));
        }
        let (id, apply_method) = match valid_unique_id {
            Some(uid) => (format!("fwupd:{uid}"), "fwupd".to_string()),
            None => {
                extra.insert("invalid_device_id".into(), serde_json::json!(true));
                extra.insert(
                    "blocked_reason".into(),
                    serde_json::json!("Refresh to identify this device."),
                );
                (format!("fwupd-invalid:{idx}"), "fwupd-invalid".to_string())
            }
        };
        out.push(UpdateItem {
            id,
            source: "fwupd".into(),
            name: dev_name.to_string(),
            current: cur_ver,
            available: avail_ver,
            size,
            security: urgency == "critical" || urgency == "high",
            description: summary,
            needs_reboot,
            apply_method,
            kind: "firmware".into(),
            extra,
        });
    }
    Ok(out)
}

pub fn check_system_source(root: &Path, running_kernel: Option<&str>) -> SourceResult {
    let mut items = Vec::new();
    let running = running_kernel
        .map(ToString::to_string)
        .or_else(|| {
            fs::read_to_string(root.join("proc/sys/kernel/osrelease"))
                .ok()
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_default();

    let need_reboot =
        root.join("var/run/reboot-required").exists() || root.join("run/reboot-required").exists();
    let pkgs_raw = fs::read_to_string(root.join("var/run/reboot-required.pkgs"))
        .or_else(|_| fs::read_to_string(root.join("run/reboot-required.pkgs")))
        .unwrap_or_default();
    let pkgs: Vec<String> = pkgs_raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    if need_reboot {
        let mut extra = BTreeMap::new();
        extra.insert("packages".into(), serde_json::json!(pkgs));
        let desc = if pkgs.is_empty() {
            "Installed updates ask for a restart.".to_string()
        } else {
            let preview: Vec<&str> = pkgs.iter().take(8).map(String::as_str).collect();
            format!(
                "Installed updates ask for a restart: {}",
                preview.join(", ")
            )
        };
        items.push(UpdateItem {
            id: "system:reboot-required".into(),
            source: "system".into(),
            name: "Restart required".into(),
            current: (!running.is_empty()).then(|| running.clone()),
            available: None,
            size: None,
            security: false,
            description: desc,
            needs_reboot: true,
            apply_method: "reboot".into(),
            kind: "reboot".into(),
            extra,
        });
    }

    // Check installed kernels under /boot/vmlinuz-*
    let mut installed_kernels = Vec::new();
    if let Ok(rd) = fs::read_dir(root.join("boot")) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if let Some(ver) = name.strip_prefix("vmlinuz-") {
                if !ver.is_empty() {
                    installed_kernels.push(ver.to_string());
                }
            }
        }
    }
    installed_kernels.sort();
    if let Some(latest_k) = installed_kernels.last() {
        if !running.is_empty() && latest_k != &running && !installed_kernels.contains(&running) {
            items.push(UpdateItem {
                id: "system:kernel".into(),
                source: "system".into(),
                name: "Linux kernel".into(),
                current: Some(running.clone()),
                available: Some(latest_k.clone()),
                size: None,
                security: false,
                description: format!("Running {running}; installed {latest_k} (restart to load)."),
                needs_reboot: true,
                apply_method: "reboot".into(),
                kind: "kernel".into(),
                extra: BTreeMap::new(),
            });
        }
    }

    // Check loaded NVIDIA kernel module vs nvidia-smi if mismatch
    if let Ok(loaded_nv) = fs::read_to_string(root.join("sys/module/nvidia/version")) {
        let loaded = loaded_nv.trim().to_string();
        if !loaded.is_empty() {
            if let Ok(drv_txt) = fs::read_to_string(root.join("proc/driver/nvidia/version")) {
                if let Some(first) = drv_txt.lines().next() {
                    if let Some(tok) = first.split_whitespace().find(|t| {
                        t.contains('.') && t.chars().next().is_some_and(|c| c.is_ascii_digit())
                    }) {
                        if tok != loaded {
                            items.push(UpdateItem {
                                id: "system:nvidia".into(),
                                source: "system".into(),
                                name: "NVIDIA driver".into(),
                                current: Some(loaded),
                                available: Some(tok.to_string()),
                                size: None,
                                security: false,
                                description: "Loaded NVIDIA kernel module differs from installed driver; restart to load.".into(),
                                needs_reboot: true,
                                apply_method: "reboot".into(),
                                kind: "driver".into(),
                                extra: BTreeMap::new(),
                            });
                        }
                    }
                }
            }
        }
    }

    let mut info = BTreeMap::new();
    info.insert("running_kernel".into(), serde_json::json!(running));
    SourceResult {
        source: "system".into(),
        available: true,
        reason: String::new(),
        error: String::new(),
        items,
        info,
        duration_s: 0.0,
    }
}

// ---------------------------------------------------------------------------
// Distro-aware recovery diagnostics (dpkg, pacman, dnf/rpm, zypper)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageRecoveryDiagnostic {
    pub manager: String,
    pub code: String,
    pub title: String,
    pub detail: String,
    pub command: String,
    #[serde(default)]
    pub affected: Vec<String>,
}

pub fn detect_pacman_db_lock(root: &Path) -> Option<PackageRecoveryDiagnostic> {
    if fs::symlink_metadata(root.join("var/lib/pacman/db.lck")).is_ok() {
        Some(PackageRecoveryDiagnostic {
            manager: "pacman".into(),
            code: "pacman-db-lock".into(),
            title: "Pacman database is locked".into(),
            detail: "Verify that no pacman or PackageKit process is running, then remove the stale lock file /var/lib/pacman/db.lck.".into(),
            command: "sudo rm /var/lib/pacman/db.lck".into(),
            affected: vec!["/var/lib/pacman/db.lck".into()],
        })
    } else {
        None
    }
}

pub fn parse_pacman_lock_error(stderr: &str) -> bool {
    let low = stderr.to_ascii_lowercase();
    low.contains("unable to lock database") || low.contains("/var/lib/pacman/db.lck")
}

pub fn parse_dnf_duplicates(text: &str) -> Vec<String> {
    let mut dups = BTreeSet::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if low.starts_with("updating ")
            || low.starts_with("repositories loaded")
            || low.starts_with("last metadata")
            || low.starts_with("error:")
            || low.starts_with("warning:")
        {
            continue;
        }
        if let Some((left, _right)) = trimmed.split_once(" is a duplicate with ") {
            let pkg = left.trim();
            if !pkg.is_empty() {
                dups.insert(pkg.to_string());
            }
            continue;
        }
        if let Some(tok) = trimmed.split_whitespace().next() {
            if strip_rpm_nevra_to_name(tok).is_some() {
                dups.insert(tok.to_string());
            }
        }
    }
    dups.into_iter().collect()
}

pub fn detect_dnf_interrupted_transaction(
    root: &Path,
    is_dnf5: bool,
    duplicates_output: Option<&str>,
) -> Option<PackageRecoveryDiagnostic> {
    let mut affected = BTreeSet::new();
    for rel_dir in ["var/lib/dnf", "var/lib/yum"] {
        if let Ok(rd) = fs::read_dir(root.join(rel_dir)) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                if name.starts_with("transaction-all.") {
                    affected.insert(name);
                }
            }
        }
    }
    for rel_journal in [
        "var/lib/dnf/history.sqlite-journal",
        "var/lib/dnf5/transaction_history.sqlite-journal",
    ] {
        if fs::symlink_metadata(root.join(rel_journal)).is_ok() {
            affected.insert(format!("/{rel_journal}"));
        }
    }
    if let Some(out) = duplicates_output {
        for pkg in parse_dnf_duplicates(out) {
            affected.insert(pkg);
        }
    }
    if affected.is_empty() {
        return None;
    }
    let command = if is_dnf5 {
        "sudo dnf5 distro-sync"
    } else {
        "sudo dnf distro-sync"
    };
    let list: Vec<String> = affected.into_iter().collect();
    let preview: Vec<&str> = list.iter().take(5).map(String::as_str).collect();
    let extra_n = list.len().saturating_sub(preview.len());
    let mut detail = format!(
        "Previous DNF/RPM transaction appears incomplete ({}",
        preview.join(", ")
    );
    if extra_n > 0 {
        detail.push_str(&format!(" +{extra_n} more"));
    }
    detail.push_str("). Reconcile packages in a terminal.");
    Some(PackageRecoveryDiagnostic {
        manager: "dnf".into(),
        code: "dnf-interrupted-transaction".into(),
        title: "Interrupted DNF/RPM transaction detected".into(),
        detail,
        command: command.into(),
        affected: list,
    })
}

pub fn parse_dnf_transaction_error(
    stderr: &str,
    is_dnf5: bool,
) -> Option<PackageRecoveryDiagnostic> {
    let low = stderr.to_ascii_lowercase();
    let is_rpmdb = low.contains("rpmdb open failed")
        || low.contains("cannot open packages index")
        || (low.contains("sqlite") && low.contains("rpmdb"));
    let is_tx = low.contains("unfinished transactions") || low.contains("duplicate");
    if !is_rpmdb && !is_tx {
        return None;
    }
    let command = if is_rpmdb {
        "sudo rpm --rebuilddb"
    } else if is_dnf5 {
        "sudo dnf5 distro-sync"
    } else {
        "sudo dnf distro-sync"
    };
    Some(PackageRecoveryDiagnostic {
        manager: "dnf".into(),
        code: "dnf-interrupted-transaction".into(),
        title: if is_rpmdb {
            "RPM database error detected".into()
        } else {
            "Interrupted DNF/RPM transaction detected".into()
        },
        detail: if is_rpmdb {
            "The RPM package database could not be opened. Rebuild it in a terminal.".into()
        } else {
            "An unfinished transaction or duplicate packages were reported. Reconcile in a terminal."
                .into()
        },
        command: command.into(),
        affected: Vec::new(),
    })
}

pub fn detect_zypper_lock(root: &Path) -> Option<PackageRecoveryDiagnostic> {
    let (lock_path, display_path) = if fs::symlink_metadata(root.join("run/zypp.pid")).is_ok() {
        (root.join("run/zypp.pid"), "/run/zypp.pid")
    } else if fs::symlink_metadata(root.join("var/run/zypp.pid")).is_ok() {
        (root.join("var/run/zypp.pid"), "/var/run/zypp.pid")
    } else {
        return None;
    };
    let pid = fs::read_to_string(&lock_path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    if let Some(pid_str) = pid {
        let active = root.join("proc").join(&pid_str).exists();
        if active {
            Some(PackageRecoveryDiagnostic {
                manager: "zypper".into(),
                code: "zypper-lock".into(),
                title: "Zypper package manager is locked".into(),
                detail: format!(
                    "Process {pid_str} currently holds {display_path}. Wait for it to finish before retrying updates."
                ),
                command: format!("ps -p {pid_str} -o pid,comm,args"),
                affected: vec![display_path.into(), format!("pid:{pid_str}")],
            })
        } else {
            Some(PackageRecoveryDiagnostic {
                manager: "zypper".into(),
                code: "zypper-lock".into(),
                title: "Stale zypper lock file detected".into(),
                detail: format!(
                    "Lock file {display_path} references PID {pid_str}, which is not running. Verify no zypper or PackageKit process is active before removing it."
                ),
                command: format!("sudo rm {display_path}"),
                affected: vec![display_path.into(), format!("pid:{pid_str}")],
            })
        }
    } else {
        Some(PackageRecoveryDiagnostic {
            manager: "zypper".into(),
            code: "zypper-lock".into(),
            title: "Stale zypper lock file detected".into(),
            detail: format!(
                "Lock file {display_path} exists without a valid running PID. Verify no zypper or PackageKit process is active before removing it."
            ),
            command: format!("sudo rm {display_path}"),
            affected: vec![display_path.into()],
        })
    }
}

pub fn parse_zypper_lock_error(stderr: &str) -> Option<PackageRecoveryDiagnostic> {
    let low = stderr.to_ascii_lowercase();
    if !low.contains("system management is locked") && !low.contains("zypp.pid") {
        return None;
    }
    let pid = low.split_once("with pid ").and_then(|(_, tail)| {
        let digits: String = tail
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        (!digits.is_empty()).then_some(digits)
    });
    let (detail, command, affected) = if let Some(pid_str) = pid {
        (
            format!(
                "Zypper reports system management is locked by process {pid_str}. Wait for it to finish before retrying."
            ),
            format!("ps -p {pid_str} -o pid,comm,args"),
            vec!["/run/zypp.pid".into(), format!("pid:{pid_str}")],
        )
    } else {
        (
            "Zypper reports system management is locked (/run/zypp.pid). Verify no zypper or PackageKit process is active.".into(),
            "sudo rm /run/zypp.pid".into(),
            vec!["/run/zypp.pid".into()],
        )
    };
    Some(PackageRecoveryDiagnostic {
        manager: "zypper".into(),
        code: "zypper-lock".into(),
        title: "Zypper package manager is locked".into(),
        detail,
        command,
        affected,
    })
}

pub fn report_recovery_diagnostics(report: &UpdatesReport) -> Vec<PackageRecoveryDiagnostic> {
    let mut out = Vec::new();
    let mut has_dpkg_diag = false;
    for src in &report.sources {
        if let Some(val) = src.info.get("recovery") {
            if let Some(arr) = val.as_array() {
                for entry in arr {
                    if let Ok(diag) =
                        serde_json::from_value::<PackageRecoveryDiagnostic>(entry.clone())
                    {
                        if diag.code == "dpkg-unconfigured" {
                            has_dpkg_diag = true;
                        }
                        out.push(diag);
                    }
                }
            } else if let Ok(diag) =
                serde_json::from_value::<PackageRecoveryDiagnostic>(val.clone())
            {
                if diag.code == "dpkg-unconfigured" {
                    has_dpkg_diag = true;
                }
                out.push(diag);
            }
        }
        if src.source == "apt" && !has_dpkg_diag {
            let pkgs: Vec<String> = src
                .info
                .get("dpkg_unconfigured")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if !pkgs.is_empty() {
                has_dpkg_diag = true;
                let preview: Vec<&str> = pkgs.iter().take(6).map(String::as_str).collect();
                let extra_n = pkgs.len().saturating_sub(preview.len());
                let mut detail = preview.join(", ");
                if extra_n > 0 {
                    detail.push_str(&format!(" (+{extra_n} more)"));
                }
                out.push(PackageRecoveryDiagnostic {
                    manager: "apt".into(),
                    code: "dpkg-unconfigured".into(),
                    title: format!(
                        "{} package{} left unconfigured by a previous transaction",
                        pkgs.len(),
                        if pkgs.len() == 1 { "" } else { "s" }
                    ),
                    detail,
                    command: "sudo dpkg --configure -a".into(),
                    affected: pkgs,
                });
            }
        }
    }
    out
}

pub fn report_non_apt_recovery_diagnostics(
    report: &UpdatesReport,
) -> Vec<PackageRecoveryDiagnostic> {
    report_recovery_diagnostics(report)
        .into_iter()
        .filter(|d| d.manager != "apt")
        .collect()
}

// ---------------------------------------------------------------------------
// Non-APT parsers: pacman, dnf/dnf5, zypper
// ---------------------------------------------------------------------------

fn is_valid_pacman_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && name.bytes().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'@' | b'.' | b'_' | b'+' | b'-')
        })
        && name.bytes().any(|b| b.is_ascii_alphanumeric())
}

pub fn is_valid_rpm_arch(arch: &str) -> bool {
    matches!(
        arch,
        "x86_64"
            | "noarch"
            | "aarch64"
            | "i686"
            | "i386"
            | "i586"
            | "armv7hl"
            | "armv7hnl"
            | "ppc64le"
            | "ppc64"
            | "s390x"
            | "riscv64"
            | "loongarch64"
            | "src"
    )
}

fn is_valid_rpm_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'~' | b'-'))
        && name.bytes().any(|b| b.is_ascii_alphanumeric())
}

fn is_valid_rpm_version(ver: &str) -> bool {
    !ver.is_empty()
        && !ver.starts_with('-')
        && ver.bytes().any(|b| b.is_ascii_digit())
        && !ver.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub fn strip_rpm_nevra_to_name(nevra: &str) -> Option<String> {
    let trimmed = nevra.trim();
    let without_arch = if let Some((stem, arch)) = trimmed.rsplit_once('.') {
        if is_valid_rpm_arch(arch) {
            stem
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    let (without_rel, _rel) = without_arch.rsplit_once('-')?;
    let (name, _ver) = without_rel.rsplit_once('-')?;
    is_valid_rpm_name(name).then(|| name.to_string())
}

pub fn parse_pacman_qu(text: &str) -> Vec<UpdateItem> {
    let mut by_id: BTreeMap<String, UpdateItem> = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if low.starts_with("warning:") || low.starts_with("error:") || trimmed.starts_with("::") {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 4 || parts[2] != "->" {
            continue;
        }
        let name = parts[0];
        if !is_valid_pacman_name(name) {
            continue;
        }
        let ignored = parts[4..]
            .iter()
            .any(|t| t.eq_ignore_ascii_case("[ignored]"));
        let (kind, reboot) = classify_package_kind(name);
        let mut extra = BTreeMap::new();
        extra.insert("pkg_name".into(), serde_json::json!(name));
        let apply_method = if ignored {
            extra.insert("held".into(), serde_json::json!(true));
            extra.insert(
                "blocker".into(),
                serde_json::json!({
                    "blocker": "held",
                    "title": "Ignored in pacman.conf",
                    "reason": format!(
                        "Package {name} is ignored in /etc/pacman.conf (IgnorePkg/IgnoreGroup), so pacman and PackageKit skip it."
                    ),
                    "command": format!("sudo pacman -S {name}"),
                    "fixable": false,
                }),
            );
            "none"
        } else {
            "packagekit"
        };
        let id = format!("pacman:{name}");
        by_id.entry(id.clone()).or_insert_with(|| UpdateItem {
            id,
            source: "pacman".into(),
            name: name.into(),
            current: Some(parts[1].into()),
            available: Some(parts[3].into()),
            size: None,
            security: false,
            description: String::new(),
            needs_reboot: reboot,
            apply_method: apply_method.into(),
            kind: kind.into(),
            extra,
        });
    }
    let mut out: Vec<UpdateItem> = by_id.into_values().collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn is_dnf_ignorable_line(trimmed: &str) -> bool {
    let low = trimmed.to_ascii_lowercase();
    low.starts_with("last metadata expiration check:")
        || low.starts_with("updating and loading repositories:")
        || low.starts_with("repositories loaded")
        || low.starts_with("security:")
        || low.starts_with("warning:")
        || low.starts_with("error:")
        || low.starts_with("failed to ")
        || low.starts_with("waiting for process ")
        || low.starts_with("ignoring ")
        || low.starts_with("skipping ")
        || low.starts_with("metadata ")
        || (low.starts_with("package ") && low.contains("version") && low.contains("repo"))
        || (low.starts_with("name ") && low.contains("arch") && low.contains("version"))
}

fn is_valid_dnf_repo_token(repo: &str) -> bool {
    !repo.is_empty()
        && !repo.starts_with('@')
        && !repo.ends_with(['.', ',', ';', ':'])
        && !repo.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub fn parse_dnf_check_update(text: &str) -> Vec<UpdateItem> {
    let mut by_id: BTreeMap<String, UpdateItem> = BTreeMap::new();
    let mut in_obsoleting = false;
    let mut pending_pkg_arch: Option<(String, String)> = None;

    let mut record = |name: &str, arch: &str, ver: &str, repo: &str| {
        if !is_valid_rpm_name(name)
            || !is_valid_rpm_arch(arch)
            || !is_valid_rpm_version(ver)
            || !is_valid_dnf_repo_token(repo)
        {
            return;
        }
        let (kind, reboot) = classify_package_kind(name);
        let security = repo.to_ascii_lowercase().contains("security");
        let mut extra = BTreeMap::new();
        extra.insert("arch".into(), serde_json::json!(arch));
        extra.insert("pkg_name".into(), serde_json::json!(name));
        extra.insert("origin".into(), serde_json::json!(repo));
        let id = format!("dnf:{name}:{arch}");
        by_id.entry(id.clone()).or_insert_with(|| UpdateItem {
            id,
            source: "dnf".into(),
            name: name.into(),
            current: None,
            available: Some(ver.into()),
            size: None,
            security,
            description: String::new(),
            needs_reboot: reboot,
            apply_method: "packagekit".into(),
            kind: kind.into(),
            extra,
        });
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            pending_pkg_arch = None;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("obsoleting packages") {
            in_obsoleting = true;
            pending_pkg_arch = None;
            continue;
        }
        if in_obsoleting {
            continue;
        }
        if is_dnf_ignorable_line(trimmed) {
            pending_pkg_arch = None;
            continue;
        }

        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if let Some((pend_name, pend_arch)) = pending_pkg_arch.take() {
            if parts.len() == 2
                && is_valid_rpm_version(parts[0])
                && is_valid_dnf_repo_token(parts[1])
            {
                record(&pend_name, &pend_arch, parts[0], parts[1]);
                continue;
            }
        }

        if parts.len() == 1 && !line.starts_with([' ', '\t']) {
            if let Some((name, arch)) = parts[0].rsplit_once('.') {
                if is_valid_rpm_name(name) && is_valid_rpm_arch(arch) {
                    pending_pkg_arch = Some((name.to_string(), arch.to_string()));
                }
            }
            continue;
        }

        if parts.len() == 3 {
            if let Some((name, arch)) = parts[0].rsplit_once('.') {
                record(name, arch, parts[1], parts[2]);
            }
            continue;
        }

        if parts.len() == 4
            && is_valid_rpm_name(parts[0])
            && is_valid_rpm_arch(parts[1])
            && is_valid_rpm_version(parts[2])
            && is_valid_dnf_repo_token(parts[3])
        {
            record(parts[0], parts[1], parts[2], parts[3]);
        }
    }

    let mut out: Vec<UpdateItem> = by_id.into_values().collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    out
}

pub fn parse_dnf_security_advisories(text: &str) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, BTreeSet<String>> = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || is_dnf_ignorable_line(trimmed) {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let adv_id = parts[0];
        if adv_id.eq_ignore_ascii_case("name")
            || adv_id.eq_ignore_ascii_case("advisory")
            || !adv_id.contains('-')
            || !adv_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
        {
            continue;
        }
        // DNF4: `<adv_id> <severity/Sec.> <nevra>`
        // DNF5: `<adv_id> <type> <severity> <nevra> <issued...>`
        let nevra_cand = if parts.len() >= 4 && strip_rpm_nevra_to_name(parts[3]).is_some() {
            parts[3]
        } else {
            parts[2]
        };
        if let Some(pkg_name) = strip_rpm_nevra_to_name(nevra_cand) {
            map.entry(pkg_name).or_default().insert(adv_id.to_string());
        }
    }
    map.into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect()
}

pub fn annotate_dnf_security_advisories(items: &mut [UpdateItem], advisory_text: &str) {
    let adv_map = parse_dnf_security_advisories(advisory_text);
    if adv_map.is_empty() {
        return;
    }
    for it in items {
        let base = it
            .extra
            .get("pkg_name")
            .and_then(|v| v.as_str())
            .unwrap_or(&it.name);
        if let Some(ids) = adv_map.get(base) {
            it.security = true;
            it.extra.insert("issues".into(), serde_json::json!(ids));
        }
    }
}

fn decode_xml_entities_strict(raw: &str) -> String {
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn extract_xml_attr(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let mut search_from = 0;
    while let Some(rel) = tag[search_from..].find(&needle) {
        let idx = search_from + rel;
        if idx > 0 && tag.as_bytes()[idx - 1].is_ascii_whitespace() {
            let rest = &tag[idx + needle.len()..];
            let end = rest.find('"')?;
            return Some(decode_xml_entities_strict(&rest[..end]));
        }
        search_from = idx + needle.len();
    }
    None
}

fn parse_zypper_xml(xml: &str) -> Vec<UpdateItem> {
    // Reject DOCTYPE/ENTITY declarations strictly to prevent XXE / entity expansion.
    let low = xml.to_ascii_lowercase();
    if low.contains("<!doctype") || low.contains("<!entity") {
        return Vec::new();
    }
    let mut by_id: BTreeMap<String, UpdateItem> = BTreeMap::new();
    let mut cursor = xml;
    while let Some(start) = cursor.find("<update ") {
        let after_start = &cursor[start..];
        let Some(tag_end) = after_start.find('>') else {
            break;
        };
        let open_tag = &after_start[..=tag_end];
        let is_self_closing = open_tag.ends_with("/>");
        let (body, next_cursor) = if is_self_closing {
            ("", &after_start[tag_end + 1..])
        } else if let Some(close_rel) = after_start[tag_end + 1..].find("</update>") {
            let b_start = tag_end + 1;
            let b_end = b_start + close_rel;
            (&after_start[b_start..b_end], &after_start[b_end + 9..])
        } else {
            ("", &after_start[tag_end + 1..])
        };
        cursor = next_cursor;

        let kind_attr = extract_xml_attr(open_tag, "kind").unwrap_or_default();
        if !kind_attr.is_empty()
            && !kind_attr.eq_ignore_ascii_case("package")
            && !kind_attr.eq_ignore_ascii_case("patch")
        {
            continue;
        }
        let Some(name) = extract_xml_attr(open_tag, "name") else {
            continue;
        };
        if !is_valid_rpm_name(&name) {
            continue;
        }
        let available = extract_xml_attr(open_tag, "edition").unwrap_or_default();
        if available.is_empty() {
            continue;
        }
        let current = extract_xml_attr(open_tag, "edition-old").filter(|s| !s.is_empty());
        let arch = extract_xml_attr(open_tag, "arch")
            .filter(|a| is_valid_rpm_arch(a))
            .unwrap_or_else(|| "noarch".into());
        let category = extract_xml_attr(open_tag, "category").unwrap_or_default();
        let origin = body
            .find("<source ")
            .and_then(|i| {
                let s = &body[i..];
                s.find('>').map(|e| &s[..=e])
            })
            .and_then(|src_tag| extract_xml_attr(src_tag, "alias"))
            .unwrap_or_default();
        let security = category.eq_ignore_ascii_case("security")
            || origin.to_ascii_lowercase().contains("security");
        let (kind, reboot) = classify_package_kind(&name);
        let mut extra = BTreeMap::new();
        extra.insert("arch".into(), serde_json::json!(arch));
        extra.insert("pkg_name".into(), serde_json::json!(name));
        if !origin.is_empty() {
            extra.insert("origin".into(), serde_json::json!(origin));
        }
        let id = format!("zypper:{name}:{arch}");
        by_id.entry(id.clone()).or_insert_with(|| UpdateItem {
            id,
            source: "zypper".into(),
            name,
            current,
            available: Some(available),
            size: None,
            security,
            description: String::new(),
            needs_reboot: reboot,
            apply_method: "packagekit".into(),
            kind: kind.into(),
            extra,
        });
    }
    let mut out: Vec<UpdateItem> = by_id.into_values().collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    out
}

pub fn parse_zypper_lu(text: &str) -> Vec<UpdateItem> {
    if text.trim_start().starts_with('<') {
        return parse_zypper_xml(text);
    }
    let mut by_id: BTreeMap<String, UpdateItem> = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.contains('|') {
            continue;
        }
        if trimmed.bytes().all(|b| matches!(b, b'-' | b'+' | b' ')) {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if cols.len() < 6 {
            continue;
        }
        let status = cols[0];
        let repo = cols[1];
        let name = cols[2];
        let current = cols[3];
        let available = cols[4];
        let arch = cols[5];
        if name.eq_ignore_ascii_case("name") || status.eq_ignore_ascii_case("s") {
            continue;
        }
        let status_low = status.to_ascii_lowercase();
        if !status_low.starts_with('v') {
            continue;
        }
        if !is_valid_rpm_name(name) || !is_valid_rpm_arch(arch) || available.is_empty() {
            continue;
        }
        let locked = status_low.contains('l');
        let (kind, reboot) = classify_package_kind(name);
        let security = repo.to_ascii_lowercase().contains("security");
        let mut extra = BTreeMap::new();
        extra.insert("arch".into(), serde_json::json!(arch));
        extra.insert("pkg_name".into(), serde_json::json!(name));
        if !repo.is_empty() {
            extra.insert("origin".into(), serde_json::json!(repo));
        }
        let apply_method = if locked {
            extra.insert("held".into(), serde_json::json!(true));
            extra.insert(
                "blocker".into(),
                serde_json::json!({
                    "blocker": "held",
                    "title": "Locked in zypper",
                    "reason": format!(
                        "Package {name} is locked in zypper (zypper addlock), so updates skip it."
                    ),
                    "command": format!("sudo zypper removelock {name}"),
                    "fixable": false,
                }),
            );
            "none"
        } else {
            "packagekit"
        };
        let id = format!("zypper:{name}:{arch}");
        by_id.entry(id.clone()).or_insert_with(|| UpdateItem {
            id,
            source: "zypper".into(),
            name: name.into(),
            current: (!current.is_empty()).then(|| current.into()),
            available: Some(available.into()),
            size: None,
            security,
            description: String::new(),
            needs_reboot: reboot,
            apply_method: apply_method.into(),
            kind: kind.into(),
            extra,
        });
    }
    let mut out: Vec<UpdateItem> = by_id.into_values().collect();
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    out
}

// ---------------------------------------------------------------------------
// UpdatesRunner trait & SystemUpdatesRunner implementation
// ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PkUpdatesList {
    Packages(Vec<String>),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PkTxResult {
    Success,
    Cancelled,
    Error { code: u32, detail: String },
}

pub trait PackageKitBackend: Send + Sync {
    fn get_updates<'a>(
        &'a self,
        cancel: Option<&'a AtomicBool>,
    ) -> UpdatesFuture<'a, Result<PkUpdatesList>>;

    fn run_transaction<'a>(
        &'a self,
        method: &'a str,
        pkg_ids: &'a [String],
        pk_source: &'a str,
        cancel: Option<&'a AtomicBool>,
        on_progress: &'a mut (dyn FnMut(UpdateProgress) + Send),
    ) -> UpdatesFuture<'a, Result<PkTxResult>>;
}

pub struct SystemPackageKitBackend;

impl PackageKitBackend for SystemPackageKitBackend {
    fn get_updates<'a>(
        &'a self,
        cancel: Option<&'a AtomicBool>,
    ) -> UpdatesFuture<'a, Result<PkUpdatesList>> {
        Box::pin(async move {
            if is_cancelled(cancel) {
                return Ok(PkUpdatesList::Cancelled);
            }
            let conn = zbus::Connection::system().await.map_err(|e| {
                AsusiusError::BackendUnavailable(format!("system bus unavailable: {e}"))
            })?;
            let pk = zbus::Proxy::new(&conn, PK_BUS, PK_PATH, PK_BUS)
                .await
                .map_err(|e| AsusiusError::Backend(format!("PackageKit unavailable: {e}")))?;
            if is_cancelled(cancel) {
                return Ok(PkUpdatesList::Cancelled);
            }
            let get_tx_path: zbus::OwnedObjectPath = pk
                .call("CreateTransaction", &())
                .await
                .map_err(|e| AsusiusError::Backend(format!("PackageKit CreateTransaction: {e}")))?;
            let get_tx = zbus::Proxy::new(&conn, PK_BUS, get_tx_path.as_str(), PK_TX_IFACE)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;

            let mut pkg_stream = get_tx
                .receive_signal("Package")
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let mut fin_stream = get_tx
                .receive_signal("Finished")
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            get_tx
                .call::<_, _, ()>("GetUpdates", &(0u64,))
                .await
                .map_err(|e| AsusiusError::Backend(format!("PackageKit GetUpdates: {e}")))?;

            let mut seen_pk_ids = Vec::new();
            let get_deadline = tokio::time::Instant::now() + Duration::from_secs(900);
            loop {
                if is_cancelled(cancel) {
                    let _ = get_tx.call::<_, _, ()>("Cancel", &()).await;
                    return Ok(PkUpdatesList::Cancelled);
                }
                if tokio::time::Instant::now() >= get_deadline {
                    let _ = get_tx.call::<_, _, ()>("Cancel", &()).await;
                    return Err(AsusiusError::Backend(
                        "PackageKit GetUpdates timed out after 900s".into(),
                    ));
                }
                tokio::select! {
                    msg = pkg_stream.next() => {
                        let Some(msg) = msg else {
                            return Err(AsusiusError::Backend(
                                "PackageKit Package signal stream ended unexpectedly".into(),
                            ));
                        };
                        if let Ok((_info, pkg_id, _summary)) = msg.body().deserialize::<(u32, String, String)>() {
                            seen_pk_ids.push(pkg_id);
                        }
                    }
                    msg = fin_stream.next() => {
                        let Some(_msg) = msg else {
                            return Err(AsusiusError::Backend(
                                "PackageKit Finished signal stream ended unexpectedly".into(),
                            ));
                        };
                        break;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
            }
            Ok(PkUpdatesList::Packages(seen_pk_ids))
        })
    }

    fn run_transaction<'a>(
        &'a self,
        method: &'a str,
        pkg_ids: &'a [String],
        pk_source: &'a str,
        cancel: Option<&'a AtomicBool>,
        on_progress: &'a mut (dyn FnMut(UpdateProgress) + Send),
    ) -> UpdatesFuture<'a, Result<PkTxResult>> {
        Box::pin(async move {
            let conn = zbus::Connection::system().await.map_err(|e| {
                AsusiusError::BackendUnavailable(format!("system bus unavailable: {e}"))
            })?;
            let pk = zbus::Proxy::new(&conn, PK_BUS, PK_PATH, PK_BUS)
                .await
                .map_err(|e| AsusiusError::Backend(format!("PackageKit unavailable: {e}")))?;
            let tx_path: zbus::OwnedObjectPath = pk
                .call("CreateTransaction", &())
                .await
                .map_err(|e| AsusiusError::Backend(format!("PackageKit CreateTransaction: {e}")))?;
            let tx = zbus::Proxy::new(&conn, PK_BUS, tx_path.as_str(), PK_TX_IFACE)
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let _ = tx
                .call::<_, _, ()>("SetHints", &(vec!["interactive=true"],))
                .await;

            let mut prog_stream = tx
                .receive_signal("ItemProgress")
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let mut err_stream = tx
                .receive_signal("ErrorCode")
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;
            let mut done_stream = tx
                .receive_signal("Finished")
                .await
                .map_err(|e| AsusiusError::Backend(e.to_string()))?;

            let flags = zbus::proxy::MethodFlags::ALLOW_INTERACTIVE_AUTH;
            let id_refs: Vec<&str> = pkg_ids.iter().map(String::as_str).collect();
            tx.call_with_flags::<_, _, ()>(method, flags, &(PK_TX_FLAG_ONLY_TRUSTED, id_refs))
                .await
                .map_err(|e| AsusiusError::Backend(format!("PackageKit {method}: {e}")))?;

            let mut last_err: Option<(u32, String)> = None;
            let tx_deadline = tokio::time::Instant::now() + Duration::from_secs(900);
            loop {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    let _ = tx.call::<_, _, ()>("Cancel", &()).await;
                    return Ok(PkTxResult::Cancelled);
                }
                if tokio::time::Instant::now() >= tx_deadline {
                    let _ = tx.call::<_, _, ()>("Cancel", &()).await;
                    return Err(AsusiusError::Backend(format!(
                        "PackageKit {method} timed out after 900s"
                    )));
                }
                tokio::select! {
                    msg = prog_stream.next() => {
                        let Some(msg) = msg else {
                            return Err(AsusiusError::Backend(
                                "PackageKit ItemProgress signal stream ended unexpectedly".into(),
                            ));
                        };
                        if let Ok((id, _st, pct)) = msg.body().deserialize::<(String, u32, u32)>() {
                            let pname = id.split(';').next().unwrap_or(&id);
                            on_progress(UpdateProgress {
                                source: pk_source.into(),
                                stage: format!("Updating {pname}"),
                                fraction: (f64::from(pct.min(100)) / 100.0) * 0.4 + 0.05,
                                line: format!("{pname}: {pct}%"),
                            });
                        }
                    }
                    msg = err_stream.next() => {
                        let Some(msg) = msg else {
                            return Err(AsusiusError::Backend(
                                "PackageKit ErrorCode signal stream ended unexpectedly".into(),
                            ));
                        };
                        if let Ok((code, details)) = msg.body().deserialize::<(u32, String)>() {
                            last_err = Some((code, details));
                        }
                    }
                    msg = done_stream.next() => {
                        let Some(msg) = msg else {
                            return Err(AsusiusError::Backend(
                                "PackageKit Finished signal stream ended unexpectedly".into(),
                            ));
                        };
                        if let Ok((exit_code, _rt)) = msg.body().deserialize::<(u32, u32)>() {
                            if exit_code == PK_EXIT_CANCELLED {
                                return Ok(PkTxResult::Cancelled);
                            }
                            if exit_code != PK_EXIT_SUCCESS {
                                let (code, detail) = last_err.unwrap_or_else(|| {
                                    (0, format!("PackageKit finished with exit code {exit_code}"))
                                });
                                return Ok(PkTxResult::Error { code, detail });
                            }
                        }
                        return Ok(PkTxResult::Success);
                    }
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
            }
        })
    }
}

pub struct SystemUpdatesRunner {
    snapd: SnapdClient,
    sysfs: crate::sysfs::SysfsBackend,
    pk: Arc<dyn PackageKitBackend>,
    history_path: Option<PathBuf>,
}

impl Default for SystemUpdatesRunner {
    fn default() -> Self {
        Self {
            snapd: SnapdClient::default(),
            sysfs: crate::sysfs::SysfsBackend::from_env(),
            pk: Arc::new(SystemPackageKitBackend),
            history_path: None,
        }
    }
}

impl SystemUpdatesRunner {
    pub fn with_sysfs(mut self, sysfs: crate::sysfs::SysfsBackend) -> Self {
        self.sysfs = sysfs;
        self
    }

    pub fn with_snapd(mut self, snapd: SnapdClient) -> Self {
        self.snapd = snapd;
        self
    }

    pub fn with_packagekit(mut self, pk: Arc<dyn PackageKitBackend>) -> Self {
        self.pk = pk;
        self
    }

    pub fn with_history_path(mut self, path: PathBuf) -> Self {
        self.history_path = Some(path);
        self
    }
    pub async fn check_with_options(
        &self,
        sys_root: &Path,
        refresh_metadata: bool,
        skip_unreachable: bool,
    ) -> Result<UpdatesReport> {
        self.check_with_options_and_mode(sys_root, refresh_metadata, skip_unreachable, true)
            .await
    }

    pub async fn check_with_options_and_mode(
        &self,
        sys_root: &Path,
        refresh_metadata: bool,
        skip_unreachable: bool,
        interactive: bool,
    ) -> Result<UpdatesReport> {
        self.check_with_sources_and_mode(
            sys_root,
            refresh_metadata,
            skip_unreachable,
            interactive,
            None,
        )
        .await
    }

    pub async fn check_with_sources_and_mode(
        &self,
        sys_root: &Path,
        refresh_metadata: bool,
        skip_unreachable: bool,
        interactive: bool,
        enabled_sources: Option<&BTreeMap<String, bool>>,
    ) -> Result<UpdatesReport> {
        let want_src = |key: &str| -> bool {
            enabled_sources
                .and_then(|m| m.get(key).copied())
                .unwrap_or(true)
        };
        let root = sys_root.to_path_buf();
        let is_fake = root != Path::new("/");

        let origins = discover_apt_origins(&root);
        let proxy = ProxyConfig::from_root_and_env(&root);
        let preflight = if origins.is_empty() || is_fake || (!refresh_metadata && !skip_unreachable)
        {
            Vec::new()
        } else {
            probe_origins(&origins, &proxy, DEFAULT_PREFLIGHT_TIMEOUT).await
        };

        let mut metadata_refreshed = false;
        let mut metadata_refresh_note = (!refresh_metadata)
            .then(|| "Using cached package metadata (metadata refresh not requested).".into());
        let mut sources = Vec::new();
        if !is_fake {
            if refresh_metadata {
                let (ok, note) = self
                    .refresh_metadata_best_effort(
                        &root,
                        &preflight,
                        interactive,
                        want_src("firmware"),
                    )
                    .await;
                metadata_refreshed = ok;
                metadata_refresh_note = note;
            }
            let (apt_res, snap_res, flatpak_res, fwupd_res) = if interactive {
                tokio::join!(
                    async {
                        if want_src("apt") {
                            Some(self.check_apt_or_distro(&root).await)
                        } else {
                            None
                        }
                    },
                    async {
                        if want_src("snap") {
                            Some(self.snapd.check().await)
                        } else {
                            None
                        }
                    },
                    async {
                        if want_src("flatpak") {
                            Some(self.check_flatpak(refresh_metadata).await)
                        } else {
                            None
                        }
                    },
                    async {
                        if want_src("firmware") {
                            Some(self.check_fwupd().await)
                        } else {
                            None
                        }
                    },
                )
            } else {
                // In background daemon mode, serialize package manager probes and trim heap
                // between steps so peak cgroup memory stays well below oomd thresholds.
                let apt = if want_src("apt") {
                    let r = self.check_apt_or_distro(&root).await;
                    crate::mem::trim_heap();
                    Some(r)
                } else {
                    None
                };
                let snap = if want_src("snap") {
                    let r = self.snapd.check().await;
                    crate::mem::trim_heap();
                    Some(r)
                } else {
                    None
                };
                let flatpak = if want_src("flatpak") {
                    let r = self.check_flatpak(refresh_metadata).await;
                    crate::mem::trim_heap();
                    Some(r)
                } else {
                    None
                };
                let fwupd = if want_src("firmware") {
                    let r = self.check_fwupd().await;
                    crate::mem::trim_heap();
                    Some(r)
                } else {
                    None
                };
                (apt, snap, flatpak, fwupd)
            };
            if let Some(r) = apt_res {
                sources.push(r);
            }
            if let Some(r) = snap_res {
                if r.available || !r.error.is_empty() {
                    sources.push(r);
                }
            }
            if let Some(r) = flatpak_res {
                if r.available || !r.error.is_empty() {
                    sources.push(r);
                }
            }
            if let Some(r) = fwupd_res {
                if r.available || !r.error.is_empty() {
                    sources.push(r);
                }
            }
        }
        if want_src("system") {
            let sys_res = check_system_source(&root, None);
            sources.push(sys_res);
        }

        let mut reboot_reasons = Vec::new();
        let reboot_required = root.join("var/run/reboot-required").exists()
            || root.join("run/reboot-required").exists()
            || sources
                .iter()
                .flat_map(|s| s.items.iter())
                .any(|i| i.source == "system" && i.needs_reboot);
        if reboot_required {
            for s in &sources {
                for it in &s.items {
                    if it.source == "system" && it.needs_reboot {
                        reboot_reasons.push(it.name.clone());
                    }
                }
            }
            if reboot_reasons.is_empty() {
                reboot_reasons.push("kernel or core system library update".into());
            }
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        Ok(UpdatesReport {
            checked_ts: now,
            sources,
            reboot_required,
            reboot_reasons,
            preflight,
            fake: is_fake,
            metadata_refreshed,
            metadata_refresh_note,
        })
    }

    async fn refresh_metadata_best_effort(
        &self,
        root: &Path,
        preflight: &[RepoProbeResult],
        interactive: bool,
        want_firmware: bool,
    ) -> (bool, Option<String>) {
        let before_mtime = latest_apt_lists_mtime(root);
        let fwupd_fut = async {
            if !want_firmware {
                return false;
            }
            matches!(
                tokio::time::timeout(
                    FWUPD_REFRESH_TIMEOUT,
                    Command::new("fwupdmgr")
                        .kill_on_drop(true)
                        .args(["refresh"])
                        .stdin(std::process::Stdio::null())
                        .output(),
                )
                .await,
                Ok(Ok(out)) if matches!(out.status.code(), Some(0 | 2))
            )
        };
        let (pk_out, fwupd_ok) = if interactive {
            tokio::join!(refresh_packagekit_cache(preflight, interactive), fwupd_fut)
        } else {
            // Serialize metadata refreshes in background daemon mode to keep cgroup peak RSS low.
            let pk = refresh_packagekit_cache(preflight, interactive).await;
            crate::mem::trim_heap();
            let fw = fwupd_fut.await;
            crate::mem::trim_heap();
            (pk, fw)
        };

        let after_mtime = latest_apt_lists_mtime(root);
        let apt_lists_updated = match (before_mtime, after_mtime) {
            (Some(b), Some(a)) => a > b,
            (None, Some(_)) => true,
            _ => false,
        };
        let refreshed =
            matches!(pk_out, PkRefreshOutcome::Success) || fwupd_ok || apt_lists_updated;

        let unreachable_hosts: Vec<String> = preflight
            .iter()
            .filter(|r| !r.reachable)
            .map(|r| r.host.clone())
            .collect();
        let note = if !unreachable_hosts.is_empty() && matches!(pk_out, PkRefreshOutcome::TimedOut)
        {
            if apt_lists_updated {
                Some(format!(
                    "Refreshed reachable package lists; stopped waiting on unreachable host(s): {}",
                    unreachable_hosts.join(", ")
                ))
            } else {
                Some(format!(
                    "Metadata refresh timed out waiting on unreachable host(s): {}",
                    unreachable_hosts.join(", ")
                ))
            }
        } else if !unreachable_hosts.is_empty() {
            Some(format!(
                "Metadata refresh queried configured sources; unreachable hosts detected: {}",
                unreachable_hosts.join(", ")
            ))
        } else if !refreshed {
            match pk_out {
                PkRefreshOutcome::Error { detail } => {
                    Some(format!("Package list refresh failed: {detail}"))
                }
                PkRefreshOutcome::TimedOut => {
                    Some("Package list refresh timed out waiting for repositories.".into())
                }
                PkRefreshOutcome::Unavailable(reason) => {
                    Some(format!("Package list refresh unavailable: {reason}"))
                }
                PkRefreshOutcome::Success => None,
            }
        } else {
            None
        };
        (refreshed, note)
    }

    pub async fn check_apt_or_distro(&self, root: &Path) -> SourceResult {
        let t0 = std::time::Instant::now();
        if which_bin("apt-get").is_some() {
            let holds = parse_dpkg_holds_file(&root.join("var/lib/dpkg/status"));

            let mut safe_names = BTreeSet::new();
            let mut safe_ok = false;
            let mut safe_cmd = Command::new("apt-get");
            safe_cmd
                .args(["-s", "-o", "Debug::NoLocking=1", "upgrade"])
                .env("LC_ALL", "C.UTF-8")
                .stdin(std::process::Stdio::null());
            if let Ok(s) = run_cmd_bounded(safe_cmd, APT_CMD_TIMEOUT).await {
                if s.status.success() {
                    safe_ok = true;
                    let stxt = String::from_utf8_lossy(&s.stdout);
                    for it in parse_apt_sim_output(&stxt, &holds, None) {
                        safe_names.insert(it.name);
                    }
                }
            }
            let mut dist_cmd = Command::new("apt-get");
            dist_cmd
                .args(["-s", "-o", "Debug::NoLocking=1", "dist-upgrade"])
                .env("LC_ALL", "C.UTF-8")
                .stdin(std::process::Stdio::null());
            let dist_out = run_cmd_bounded(dist_cmd, APT_CMD_TIMEOUT).await;

            let mut res = SourceResult {
                source: "apt".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::new(),
                duration_s: 0.0,
            };
            res.info.insert(
                "method".into(),
                serde_json::json!("apt-get -s dist-upgrade"),
            );
            if let Some(ts) = latest_apt_lists_mtime(root) {
                res.info.insert("lists_mtime".into(), serde_json::json!(ts));
            }

            match dist_out {
                Ok(out) if out.status.success() => {
                    let txt = String::from_utf8_lossy(&out.stdout);
                    let mut items =
                        parse_apt_sim_output(&txt, &holds, safe_ok.then_some(&safe_names));
                    if !items.is_empty() {
                        let pkg_names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
                        let mut policy_cmd = Command::new("apt-cache");
                        policy_cmd.arg("policy").args(&pkg_names);
                        policy_cmd
                            .env("LC_ALL", "C.UTF-8")
                            .stdin(std::process::Stdio::null());
                        if let Ok(pol) = run_cmd_bounded(policy_cmd, APT_CMD_TIMEOUT).await {
                            if pol.status.success() {
                                annotate_apt_items_from_policy(
                                    &mut items,
                                    &String::from_utf8_lossy(&pol.stdout),
                                );
                            }
                        }
                        // Fetch short descriptions & download sizes via apt-cache show
                        let mut show_cmd = Command::new("apt-cache");
                        show_cmd.arg("show").args(&pkg_names);
                        show_cmd
                            .env("LC_ALL", "C.UTF-8")
                            .stdin(std::process::Stdio::null());
                        if let Ok(sh) = run_cmd_bounded(show_cmd, APT_CMD_TIMEOUT).await {
                            if sh.status.success() {
                                let meta_map =
                                    parse_apt_show_meta(&String::from_utf8_lossy(&sh.stdout));
                                for it in &mut items {
                                    let (base, arch) = split_apt_pkg_arch(
                                        &it.name,
                                        it.extra.get("arch").and_then(|v| v.as_str()),
                                    );
                                    let avail = it.available.clone().unwrap_or_default();
                                    let found = meta_map
                                        .get(&(base.clone(), arch.clone(), avail.clone()))
                                        .or_else(|| {
                                            meta_map.get(&(
                                                base.clone(),
                                                "all".to_string(),
                                                avail.clone(),
                                            ))
                                        })
                                        .or_else(|| {
                                            meta_map
                                                .iter()
                                                .find(|((p, _, v), _)| p == &base && v == &avail)
                                                .map(|(_, val)| val)
                                        });
                                    if let Some((desc, size)) = found {
                                        if !desc.is_empty() {
                                            it.description = desc.clone();
                                        }
                                        if it.size.is_none() {
                                            it.size = *size;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let mut unconfigured: BTreeSet<String> =
                        parse_apt_unconfigured(&txt).into_iter().collect();
                    if which_bin("dpkg").is_some() {
                        let mut audit_cmd = Command::new("dpkg");
                        audit_cmd
                            .arg("--audit")
                            .env("LC_ALL", "C.UTF-8")
                            .stdin(std::process::Stdio::null());
                        if let Ok(au) = run_cmd_bounded(audit_cmd, Duration::from_secs(5)).await {
                            for pkg in parse_dpkg_audit(&String::from_utf8_lossy(&au.stdout)) {
                                unconfigured.insert(pkg);
                            }
                        }
                    }
                    if !unconfigured.is_empty() {
                        let list: Vec<String> = unconfigured.into_iter().collect();
                        res.info
                            .insert("dpkg_unconfigured".into(), serde_json::json!(list));
                    }
                    res.items = items;
                }
                Ok(out) => {
                    res.error = String::from_utf8_lossy(&out.stderr).trim().to_string();
                }
                Err(e) => {
                    res.error = e.to_string();
                }
            }
            res.duration_s = t0.elapsed().as_secs_f64();
            crate::mem::trim_heap();
            return res;
        }

        if let Some(cmd) = which_bin("dnf5").or_else(|| which_bin("dnf")) {
            let is_dnf5 = cmd.ends_with("dnf5");
            let sub = if is_dnf5 {
                "check-upgrade"
            } else {
                "check-update"
            };
            let mut dnf_cmd = Command::new(&cmd);
            dnf_cmd
                .args([sub, "-q"])
                .env("LC_ALL", "C.UTF-8")
                .stdin(std::process::Stdio::null());
            let out = run_cmd_bounded(dnf_cmd, APT_CMD_TIMEOUT).await;
            let mut res = SourceResult {
                source: "dnf".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::from([(
                    "method".into(),
                    serde_json::json!(format!("{cmd} {sub}")),
                )]),
                duration_s: 0.0,
            };
            match out {
                Ok(o) => {
                    if o.status.code() == Some(100) {
                        let mut items = parse_dnf_check_update(&String::from_utf8_lossy(&o.stdout));
                        if !items.is_empty() {
                            if which_bin("rpm").is_some() {
                                let names: Vec<String> = items
                                    .iter()
                                    .map(|i| i.name.clone())
                                    .collect::<BTreeSet<_>>()
                                    .into_iter()
                                    .collect();
                                let mut rpm_cmd = Command::new("rpm");
                                rpm_cmd
                                    .args([
                                        "-q",
                                        "--qf",
                                        "%{NAME}\t%{ARCH}\t%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n",
                                    ])
                                    .args(&names)
                                    .env("LC_ALL", "C.UTF-8")
                                    .stdin(std::process::Stdio::null());
                                if let Ok(rq) =
                                    run_cmd_bounded(rpm_cmd, Duration::from_secs(10)).await
                                {
                                    let ver_map = parse_rpm_query_versions(
                                        &String::from_utf8_lossy(&rq.stdout),
                                    );
                                    for it in &mut items {
                                        let arch = it
                                            .extra
                                            .get("arch")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        if let Some(evr) = ver_map
                                            .get(&(it.name.clone(), arch.to_string()))
                                            .or_else(|| {
                                                ver_map
                                                    .iter()
                                                    .find(|((n, _), _)| n == &it.name)
                                                    .map(|(_, v)| v)
                                            })
                                        {
                                            it.current = Some(evr.clone());
                                        }
                                    }
                                }
                            }
                            let mut adv_cmd = Command::new(&cmd);
                            if is_dnf5 {
                                adv_cmd.args(["advisory", "list", "--updates", "--security", "-q"]);
                            } else {
                                adv_cmd.args([
                                    "updateinfo",
                                    "list",
                                    "--updates",
                                    "--security",
                                    "-q",
                                ]);
                            }
                            adv_cmd
                                .env("LC_ALL", "C.UTF-8")
                                .stdin(std::process::Stdio::null());
                            if let Ok(ao) = run_cmd_bounded(adv_cmd, Duration::from_secs(15)).await
                            {
                                if ao.status.success() {
                                    annotate_dnf_security_advisories(
                                        &mut items,
                                        &String::from_utf8_lossy(&ao.stdout),
                                    );
                                }
                            }
                        }
                        res.items = items;
                    } else if !o.status.success() {
                        res.error = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    }
                }
                Err(e) => {
                    res.error = e.to_string();
                }
            }
            let mut dup_cmd = Command::new(&cmd);
            dup_cmd
                .args(["check", "--duplicates"])
                .env("LC_ALL", "C.UTF-8")
                .stdin(std::process::Stdio::null());
            let dup_out = run_cmd_bounded(dup_cmd, Duration::from_secs(5))
                .await
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
            if let Some(diag) =
                detect_dnf_interrupted_transaction(root, is_dnf5, dup_out.as_deref())
                    .or_else(|| parse_dnf_transaction_error(&res.error, is_dnf5))
            {
                res.info
                    .insert("recovery".into(), serde_json::json!([diag]));
            }
            res.duration_s = t0.elapsed().as_secs_f64();
            crate::mem::trim_heap();
            return res;
        }

        if which_bin("pacman").is_some() {
            let mut pac_cmd = Command::new("pacman");
            pac_cmd
                .args(["-Qu"])
                .env("LC_ALL", "C.UTF-8")
                .stdin(std::process::Stdio::null());
            let out = run_cmd_bounded(pac_cmd, APT_CMD_TIMEOUT).await;
            let mut res = SourceResult {
                source: "pacman".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::from([("method".into(), serde_json::json!("pacman -Qu"))]),
                duration_s: 0.0,
            };
            match out {
                Ok(o) => {
                    let stdout = String::from_utf8_lossy(&o.stdout);
                    let stderr = String::from_utf8_lossy(&o.stderr);
                    res.items = parse_pacman_qu(&stdout);
                    if !o.status.success() && !stderr.trim().is_empty() {
                        res.error = stderr.trim().to_string();
                    }
                }
                Err(e) => {
                    res.error = e.to_string();
                }
            }
            if let Some(diag) = detect_pacman_db_lock(root).or_else(|| {
                parse_pacman_lock_error(&res.error).then(|| PackageRecoveryDiagnostic {
                    manager: "pacman".into(),
                    code: "pacman-db-lock".into(),
                    title: "Pacman database is locked".into(),
                    detail: "Verify that no pacman or PackageKit process is running, then remove the stale lock file /var/lib/pacman/db.lck.".into(),
                    command: "sudo rm /var/lib/pacman/db.lck".into(),
                    affected: vec!["/var/lib/pacman/db.lck".into()],
                })
            }) {
                res.info
                    .insert("recovery".into(), serde_json::json!([diag]));
            }
            res.duration_s = t0.elapsed().as_secs_f64();
            crate::mem::trim_heap();
            return res;
        }

        if which_bin("zypper").is_some() {
            let mut zyp_cmd = Command::new("zypper");
            zyp_cmd
                .args(["--non-interactive", "--no-refresh", "list-updates"])
                .env("LC_ALL", "C.UTF-8")
                .stdin(std::process::Stdio::null());
            let out = run_cmd_bounded(zyp_cmd, APT_CMD_TIMEOUT).await;
            let mut res = SourceResult {
                source: "zypper".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::from([(
                    "method".into(),
                    serde_json::json!("zypper --non-interactive --no-refresh list-updates"),
                )]),
                duration_s: 0.0,
            };
            let mut stderr_text = String::new();
            match out {
                Ok(o) => {
                    let code = o.status.code();
                    let stdout = String::from_utf8_lossy(&o.stdout);
                    stderr_text = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    if matches!(code, Some(0 | 100)) {
                        res.items = parse_zypper_lu(&stdout);
                    } else if code == Some(7) {
                        res.error = if stderr_text.is_empty() {
                            "System management is locked by another process (/run/zypp.pid).".into()
                        } else {
                            stderr_text.clone()
                        };
                    } else if !o.status.success() {
                        res.error = stderr_text.clone();
                    }
                }
                Err(e) => {
                    res.error = e.to_string();
                }
            }
            if let Some(diag) =
                detect_zypper_lock(root).or_else(|| parse_zypper_lock_error(&stderr_text))
            {
                res.info
                    .insert("recovery".into(), serde_json::json!([diag]));
            }
            res.duration_s = t0.elapsed().as_secs_f64();
            crate::mem::trim_heap();
            return res;
        }

        SourceResult {
            source: "apt".into(),
            available: false,
            reason: "no supported system package manager found".into(),
            error: String::new(),
            items: Vec::new(),
            info: BTreeMap::new(),
            duration_s: t0.elapsed().as_secs_f64(),
        }
    }

    async fn check_flatpak(&self, refresh_metadata: bool) -> SourceResult {
        let t0 = std::time::Instant::now();
        if which_bin("flatpak").is_none() {
            return SourceResult {
                source: "flatpak".into(),
                available: false,
                reason: "flatpak is not installed".into(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::new(),
                duration_s: t0.elapsed().as_secs_f64(),
            };
        }
        let mut installed = HashMap::new();
        let mut errors = Vec::new();
        let mut list_cmd = Command::new("flatpak");
        list_cmd
            .args([
                "list",
                "--columns=application,version,branch,arch,installation",
            ])
            .env("LC_ALL", "C.UTF-8")
            .stdin(std::process::Stdio::null());
        if let Ok(o) = run_cmd_bounded(list_cmd, FLATPAK_CMD_TIMEOUT).await {
            if o.status.success() {
                installed = parse_flatpak_list(&String::from_utf8_lossy(&o.stdout));
            } else {
                errors.push(String::from_utf8_lossy(&o.stderr).trim().to_string());
            }
        }
        let mut items = Vec::new();
        let mut used_cached_fallback = !refresh_metadata;
        for inst in ["system", "user"] {
            if inst == "user" && !installed.keys().any(|k| k.2 == "user") {
                continue;
            }
            let inst_flag = format!("--{inst}");
            let live_out = if refresh_metadata {
                let mut cmd = Command::new("flatpak");
                cmd.kill_on_drop(true)
                    .args([
                        "remote-ls",
                        &inst_flag,
                        "--updates",
                        "--columns=application,version,branch,arch,origin,download-size",
                    ])
                    .env("LC_ALL", "C.UTF-8")
                    .stdin(std::process::Stdio::null());
                match tokio::time::timeout(FLATPAK_REMOTE_LS_TIMEOUT, cmd.output()).await {
                    Ok(Ok(o)) if o.status.success() => Some(o),
                    _ => {
                        used_cached_fallback = true;
                        None
                    }
                }
            } else {
                None
            };
            if let Some(o) = live_out {
                items.extend(parse_flatpak_remote_ls(
                    &String::from_utf8_lossy(&o.stdout),
                    inst,
                    &installed,
                ));
                continue;
            }
            let mut cached_cmd = Command::new("flatpak");
            cached_cmd
                .args([
                    "remote-ls",
                    &inst_flag,
                    "--updates",
                    "--cached",
                    "--columns=application,version,branch,arch,origin,download-size",
                ])
                .env("LC_ALL", "C.UTF-8")
                .stdin(std::process::Stdio::null());
            if let Ok(o) = run_cmd_bounded(cached_cmd, FLATPAK_CMD_TIMEOUT).await {
                if o.status.success() {
                    items.extend(parse_flatpak_remote_ls(
                        &String::from_utf8_lossy(&o.stdout),
                        inst,
                        &installed,
                    ));
                } else {
                    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    if !err.is_empty() {
                        errors.push(format!("{inst}: {err}"));
                    }
                }
            }
        }
        let method_label = if refresh_metadata && !used_cached_fallback {
            "flatpak remote-ls --updates"
        } else {
            "flatpak remote-ls --cached"
        };
        SourceResult {
            source: "flatpak".into(),
            available: true,
            reason: String::new(),
            error: errors.join("; "),
            items,
            info: BTreeMap::from([
                ("installed".into(), serde_json::json!(installed.len())),
                ("method".into(), serde_json::json!(method_label)),
            ]),
            duration_s: t0.elapsed().as_secs_f64(),
        }
    }

    async fn check_fwupd(&self) -> SourceResult {
        let t0 = std::time::Instant::now();
        if which_bin("fwupdmgr").is_none() {
            return SourceResult {
                source: "fwupd".into(),
                available: false,
                reason: "fwupdmgr is not installed".into(),
                error: String::new(),
                items: Vec::new(),
                info: BTreeMap::new(),
                duration_s: t0.elapsed().as_secs_f64(),
            };
        }
        let mut fw_cmd = Command::new("fwupdmgr");
        fw_cmd
            .args(["get-updates", "--json"])
            .env("LC_ALL", "C.UTF-8")
            .stdin(std::process::Stdio::null());
        let out = run_cmd_bounded(fw_cmd, FWUPD_CMD_TIMEOUT).await;
        let mut res = SourceResult {
            source: "fwupd".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items: Vec::new(),
            info: BTreeMap::from([(
                "method".into(),
                serde_json::json!("fwupdmgr get-updates --json"),
            )]),
            duration_s: t0.elapsed().as_secs_f64(),
        };
        match out {
            Ok(o) => {
                let stdout = String::from_utf8_lossy(&o.stdout);
                if stdout.trim_start().starts_with('{') {
                    match parse_fwupd_json(&stdout) {
                        Ok(items) => res.items = items,
                        Err(e) => res.error = e.to_string(),
                    }
                } else if !o.status.success() && o.status.code() != Some(2) {
                    res.error = String::from_utf8_lossy(&o.stderr).trim().to_string();
                }
            }
            Err(e) => res.error = e.to_string(),
        }
        res.duration_s = t0.elapsed().as_secs_f64();
        res
    }

    pub async fn apply_with_progress<F>(
        &self,
        report: &UpdatesReport,
        selection: &ApplySelection,
        cancel: Option<&AtomicBool>,
        mut on_progress: F,
    ) -> Result<UpdateRunRecord>
    where
        F: FnMut(UpdateProgress) + Send,
    {
        let selected = filter_selected_items(report, selection);
        let started_ts = now_unix_s();
        if selection.dry_run {
            let items = selected
                .into_iter()
                .map(|i| UpdateRunItem {
                    id: i.id.clone(),
                    source: i.source.clone(),
                    name: i.name.clone(),
                    old_version: i.current.clone(),
                    new_version: None,
                    requested_version: i.available.clone(),
                    reported_version: None,
                    observed_version: None,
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

        let before_versions = capture_installed_versions(&selected).await;
        let mut run_items: Vec<UpdateRunItem> = Vec::with_capacity(selected.len());
        let mut errors_by_id: HashMap<String, String> = HashMap::new();
        let mut skipped_ids: HashSet<String> = HashSet::new();

        // 1. System packages (APT / DNF / pacman / zypper) via PackageKit
        let apt_items: Vec<&UpdateItem> = selected
            .iter()
            .copied()
            .filter(|i| {
                matches!(i.source.as_str(), "apt" | "dnf" | "pacman" | "zypper")
                    || i.apply_method.starts_with("packagekit")
            })
            .collect();
        let mut dpkg_unconfigured: BTreeSet<String> = BTreeSet::new();
        if !apt_items.is_empty() {
            if apt_items.iter().any(|i| i.source == "apt") && which_bin("dpkg").is_some() {
                let mut audit_cmd = Command::new("dpkg");
                audit_cmd
                    .arg("--audit")
                    .env("LC_ALL", "C.UTF-8")
                    .stdin(std::process::Stdio::null());
                if let Ok(au) = run_cmd_bounded(audit_cmd, Duration::from_secs(5)).await {
                    for pkg in parse_dpkg_audit(&String::from_utf8_lossy(&au.stdout)) {
                        dpkg_unconfigured.insert(pkg);
                    }
                }
            }
            let pending_apt: Vec<&UpdateItem> = apt_items
                .iter()
                .copied()
                .filter(|it| {
                    let canon = if it.source == "apt" {
                        canonical_apt_item_id(&it.id, it.extra.get("arch").and_then(|v| v.as_str()))
                    } else {
                        it.id.clone()
                    };
                    let broken = if it.source == "apt" {
                        let (base, _) = split_apt_pkg_arch(
                            &it.name,
                            it.extra.get("arch").and_then(|v| v.as_str()),
                        );
                        dpkg_unconfigured.contains(&it.name) || dpkg_unconfigured.contains(&base)
                    } else {
                        false
                    };
                    let already_at_target = !broken
                        && it.available.is_some()
                        && before_versions
                            .get(&canon)
                            .or_else(|| before_versions.get(&it.id))
                            == it.available.as_ref();
                    !already_at_target
                })
                .collect();
            if !pending_apt.is_empty() {
                let pk_source = pending_apt[0].source.as_str();
                if is_cancelled(cancel) {
                    for it in &pending_apt {
                        skipped_ids.insert(it.id.clone());
                    }
                } else {
                    on_progress(UpdateProgress {
                        source: pk_source.into(),
                        stage: "Preparing PackageKit transaction".into(),
                        fraction: 0.05,
                        line: format!("Resolving {} package(s)…", pending_apt.len()),
                    });
                    apply_packagekit_items(
                        self.pk.as_ref(),
                        self.sysfs.root(),
                        &pending_apt,
                        &dpkg_unconfigured,
                        &selection.install_with_deps_ids,
                        cancel,
                        &mut skipped_ids,
                        &mut errors_by_id,
                        &mut on_progress,
                    )
                    .await;
                }
            }
        }

        // 2. Snap
        let snap_items: Vec<&UpdateItem> = selected
            .iter()
            .copied()
            .filter(|i| i.source == "snap")
            .collect();
        if !snap_items.is_empty() {
            if is_cancelled(cancel) {
                for it in &snap_items {
                    skipped_ids.insert(it.id.clone());
                }
            } else {
                let snap_names: Vec<String> = snap_items.iter().map(|i| i.name.clone()).collect();
                on_progress(UpdateProgress {
                    source: "snap".into(),
                    stage: "Refreshing snaps".into(),
                    fraction: 0.3,
                    line: format!("snapd refresh: {}", snap_names.join(", ")),
                });
                match self.snapd.start_refresh(&snap_names).await {
                    Ok(change_id) => {
                        if let Err(e) = self
                            .snapd
                            .wait_change(&change_id, cancel, |frac, msg| {
                                on_progress(UpdateProgress {
                                    source: "snap".into(),
                                    stage: "Refreshing snaps".into(),
                                    fraction: 0.3 + frac * 0.25,
                                    line: msg.to_string(),
                                });
                            })
                            .await
                        {
                            let msg = e.to_string();
                            for it in &snap_items {
                                errors_by_id.insert(it.id.clone(), msg.clone());
                            }
                        }
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        for it in &snap_items {
                            errors_by_id.insert(it.id.clone(), msg.clone());
                        }
                    }
                }
            }
        }

        // 3. Flatpak (system & user)
        for inst in ["user", "system"] {
            let fp_items: Vec<&UpdateItem> = selected
                .iter()
                .copied()
                .filter(|i| i.source == "flatpak" && i.apply_method == format!("flatpak-{inst}"))
                .collect();
            if fp_items.is_empty() {
                continue;
            }
            if is_cancelled(cancel) {
                for it in &fp_items {
                    skipped_ids.insert(it.id.clone());
                }
                continue;
            }
            let (valid_ids, refs, invalid_ids) = partition_flatpak_refs(&fp_items);
            for id in invalid_ids {
                errors_by_id.insert(id, "missing or invalid Flatpak ref".into());
            }
            if refs.is_empty() {
                continue;
            }
            on_progress(UpdateProgress {
                source: "flatpak".into(),
                stage: format!("Updating Flatpak ({inst})"),
                fraction: 0.6,
                line: format!("flatpak update --{inst} -- {}", refs.join(" ")),
            });
            let mut cmd = Command::new("flatpak");
            cmd.args([
                "update",
                "-y",
                "--noninteractive",
                &format!("--{inst}"),
                "--",
            ]);
            cmd.args(&refs);
            if let Err(e) = stream_command_progress(
                cmd,
                "flatpak",
                cancel,
                CancelPolicy::TerminateChild,
                &mut on_progress,
            )
            .await
            {
                let msg = e.to_string();
                for id in &valid_ids {
                    errors_by_id.insert(id.clone(), msg.clone());
                }
            }
        }

        // 4. Firmware (fwupdmgr)
        let fw_items: Vec<&UpdateItem> = selected
            .iter()
            .copied()
            .filter(|i| i.source == "fwupd")
            .collect();
        for it in &fw_items {
            if is_cancelled(cancel) {
                skipped_ids.insert(it.id.clone());
                continue;
            }
            let dev_id = match validate_fwupd_launch_target(it, report) {
                Ok(id) => id,
                Err(e) => {
                    errors_by_id.insert(it.id.clone(), e.to_string());
                    continue;
                }
            };
            if let Err(e) = check_firmware_power_prereq(&self.sysfs, it) {
                errors_by_id.insert(it.id.clone(), e.to_string());
                continue;
            }
            if is_cancelled(cancel) {
                skipped_ids.insert(it.id.clone());
                continue;
            }
            on_progress(UpdateProgress {
                source: "fwupd".into(),
                stage: format!("Installing firmware {}", it.name),
                fraction: 0.8,
                line: format!("fwupdmgr update {dev_id}"),
            });
            let mut cmd = Command::new("fwupdmgr");
            cmd.args(["update", "-y", "--no-reboot-check", &dev_id]);
            if let Err(e) = stream_command_progress(
                cmd,
                "fwupd",
                cancel,
                CancelPolicy::LetCommitFinish,
                &mut on_progress,
            )
            .await
            {
                errors_by_id.insert(it.id.clone(), e.to_string());
            }
        }

        // Post-apply verifier readback (verify.py parity)
        let active_selected: Vec<&UpdateItem> = selected
            .iter()
            .copied()
            .filter(|i| !skipped_ids.contains(&i.id))
            .collect();
        let after_versions = if active_selected.is_empty() {
            BTreeMap::new()
        } else {
            on_progress(UpdateProgress {
                source: "verify".into(),
                stage: "Verifying installed versions".into(),
                fraction: 0.95,
                line: "Re-querying package databases…".into(),
            });
            capture_installed_versions(&active_selected).await
        };
        let diffs = diff_package_versions(&before_versions, &after_versions);

        for it in &selected {
            if skipped_ids.contains(&it.id) {
                run_items.push(UpdateRunItem {
                    id: it.id.clone(),
                    source: it.source.clone(),
                    name: it.name.clone(),
                    old_version: it.current.clone(),
                    new_version: None,
                    requested_version: it.available.clone(),
                    reported_version: None,
                    observed_version: None,
                    status: "skipped".into(),
                    error: None,
                });
                continue;
            }
            let canon_id = if it.source == "apt" {
                canonical_apt_item_id(&it.id, it.extra.get("arch").and_then(|v| v.as_str()))
            } else {
                it.id.clone()
            };
            let (base_name, _) = if it.source == "apt" {
                split_apt_pkg_arch(&it.name, it.extra.get("arch").and_then(|v| v.as_str()))
            } else {
                (it.name.clone(), String::new())
            };
            let is_broken = it.source == "apt"
                && (dpkg_unconfigured.contains(&it.name) || dpkg_unconfigured.contains(&base_name));
            let after = after_versions
                .get(&canon_id)
                .or_else(|| after_versions.get(&it.id))
                .cloned();
            let already_installed_clean =
                !is_broken && it.available.is_some() && after.as_deref() == it.available.as_deref();
            let err = if already_installed_clean {
                None
            } else {
                errors_by_id.get(&it.id).cloned()
            };
            let reported = if err.is_none() {
                it.available.clone()
            } else {
                None
            };
            let status = if err.is_some() {
                "failed"
            } else if it.needs_reboot {
                "restart"
            } else if after.is_none() {
                "unverified"
            } else if already_installed_clean {
                "installed"
            } else if after.as_deref() == it.current.as_deref() {
                "pending"
            } else {
                "installed"
            };
            run_items.push(UpdateRunItem {
                id: it.id.clone(),
                source: it.source.clone(),
                name: it.name.clone(),
                old_version: it.current.clone(),
                new_version: after.clone(),
                requested_version: it.available.clone(),
                reported_version: reported,
                observed_version: after,
                status: status.into(),
                error: err,
            });
        }

        let finished_ts = now_unix_s();
        let rec = UpdateRunRecord {
            started_ts,
            finished_ts,
            trigger: "manual".into(),
            reboot_required: run_items.iter().any(|r| {
                r.status == "restart" || (r.status == "installed" && r.name.starts_with("linux-"))
            }),
            items: run_items,
            diffs,
        };
        let store = match self.history_path {
            Some(ref p) => UpdatesHistoryStore::new(p.clone()),
            None => UpdatesHistoryStore::default(),
        };
        let _ = store.append(&rec);
        Ok(rec)
    }
}

impl UpdatesRunner for SystemUpdatesRunner {
    fn check(&self, sys_root: &Path) -> UpdatesFuture<'_, Result<UpdatesReport>> {
        let root = sys_root.to_path_buf();
        Box::pin(async move { self.check_with_options(&root, false, true).await })
    }

    fn apply<'a>(
        &'a self,
        report: &'a UpdatesReport,
        selection: &'a ApplySelection,
    ) -> UpdatesFuture<'a, Result<UpdateRunRecord>> {
        Box::pin(async move {
            self.apply_with_progress(report, selection, None, |_| {})
                .await
        })
    }

    fn fetch_changelog<'a>(
        &'a self,
        item: &'a UpdateItem,
    ) -> UpdatesFuture<'a, Result<ChangelogEntry>> {
        Box::pin(async move {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mut raw = String::new();
            if item.source == "apt" && is_valid_package_name(&item.name) {
                if let Ok(Ok(out)) = tokio::time::timeout(
                    Duration::from_secs(10),
                    Command::new("apt-get")
                        .kill_on_drop(true)
                        .args(["changelog", &item.name])
                        .env("LC_ALL", "C.UTF-8")
                        .stdin(std::process::Stdio::null())
                        .output(),
                )
                .await
                {
                    if out.status.success() {
                        let s = String::from_utf8_lossy(&out.stdout).into_owned();
                        if !s.trim().is_empty() {
                            raw = s;
                        }
                    }
                }
                if raw.is_empty() {
                    if let Ok(out) = Command::new("apt-cache")
                        .args(["show", &item.name])
                        .env("LC_ALL", "C.UTF-8")
                        .stdin(std::process::Stdio::null())
                        .output()
                        .await
                    {
                        if out.status.success() {
                            raw = format!(
                                "Online changelog unavailable for {}.\n\n{}",
                                item.name,
                                String::from_utf8_lossy(&out.stdout)
                            );
                        }
                    }
                }
            } else if let Some(notes) = item.extra.get("release_notes").and_then(|v| v.as_str()) {
                raw = notes.to_string();
            } else if !item.description.is_empty() {
                raw = item.description.clone();
            }
            if raw.trim().is_empty() {
                raw = format!("No online changelog available for {}.", item.name);
            }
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

fn now_unix_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn which_bin(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn parse_apt_show_meta(txt: &str) -> HashMap<(String, String, String), (String, Option<u64>)> {
    let mut out = HashMap::new();
    let mut pkg = String::new();
    let mut arch = String::new();
    let mut ver = String::new();
    let mut desc = String::new();
    let mut size: Option<u64> = None;
    for line in txt.lines() {
        if line.trim().is_empty() {
            if !pkg.is_empty() && !ver.is_empty() {
                out.insert(
                    (pkg.clone(), arch.clone(), ver.clone()),
                    (desc.clone(), size),
                );
            }
            pkg.clear();
            arch.clear();
            ver.clear();
            desc.clear();
            size = None;
            continue;
        }
        if let Some(v) = line.strip_prefix("Package: ") {
            pkg = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("Architecture: ") {
            arch = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("Version: ") {
            ver = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("Size: ") {
            size = v.trim().parse::<u64>().ok();
        } else if let Some(v) = line
            .strip_prefix("Description-en: ")
            .or_else(|| line.strip_prefix("Description: "))
        {
            desc = v.trim().to_string();
        }
    }
    if !pkg.is_empty() && !ver.is_empty() {
        out.insert((pkg, arch, ver), (desc, size));
    }
    out
}

fn parse_rpm_query_versions(stdout: &str) -> HashMap<(String, String), String> {
    let mut out = HashMap::new();
    for line in stdout.lines() {
        let mut cols = line.split('\t');
        let Some(name) = cols.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(arch) = cols.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(evr) = cols.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if !name.contains(' ') && is_valid_rpm_name(name) && is_valid_rpm_arch(arch) {
            out.insert((name.to_string(), arch.to_string()), evr.to_string());
        }
    }
    out
}

fn distro_recovery_hint_for_error(root: &Path, source: &str, err: &str) -> Option<String> {
    let diag = match source {
        "pacman" => detect_pacman_db_lock(root).or_else(|| {
            parse_pacman_lock_error(err).then(|| PackageRecoveryDiagnostic {
                manager: "pacman".into(),
                code: "pacman-db-lock".into(),
                title: "Pacman database is locked".into(),
                detail: String::new(),
                command: "sudo rm /var/lib/pacman/db.lck".into(),
                affected: Vec::new(),
            })
        }),
        "dnf" => {
            let is_dnf5 = which_bin("dnf5").is_some();
            detect_dnf_interrupted_transaction(root, is_dnf5, None)
                .or_else(|| parse_dnf_transaction_error(err, is_dnf5))
        }
        "zypper" => detect_zypper_lock(root).or_else(|| parse_zypper_lock_error(err)),
        _ => None,
    }?;
    Some(format!(
        " — {}. Run in terminal: {}",
        diag.title, diag.command
    ))
}

async fn capture_installed_versions(items: &[&UpdateItem]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let apt_names: Vec<String> = items
        .iter()
        .filter(|i| i.source == "apt")
        .map(|i| i.name.clone())
        .collect();
    if !apt_names.is_empty() {
        let mut cmd = Command::new("dpkg-query");
        cmd.args(["-W", "-f=${Package}:${Architecture}\t${Version}\n"]);
        cmd.args(&apt_names);
        if let Ok(out) = cmd.stdin(std::process::Stdio::null()).output().await {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some((pa, ver)) = line.split_once('\t') {
                    map.insert(format!("apt:{pa}"), ver.trim().to_string());
                }
            }
        }
    }
    let rpm_sources: BTreeSet<&str> = items
        .iter()
        .filter(|i| matches!(i.source.as_str(), "dnf" | "zypper"))
        .map(|i| i.source.as_str())
        .collect();
    if !rpm_sources.is_empty() {
        let rpm_names: Vec<String> = items
            .iter()
            .filter(|i| matches!(i.source.as_str(), "dnf" | "zypper"))
            .map(|i| {
                i.extra
                    .get("pkg_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&i.name)
                    .to_string()
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !rpm_names.is_empty() {
            let mut cmd = Command::new("rpm");
            cmd.args([
                "-q",
                "--qf",
                "%{NAME}\t%{ARCH}\t%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n",
            ]);
            cmd.args(&rpm_names);
            if let Ok(out) = cmd
                .env("LC_ALL", "C.UTF-8")
                .stdin(std::process::Stdio::null())
                .output()
                .await
            {
                let versions = parse_rpm_query_versions(&String::from_utf8_lossy(&out.stdout));
                for src in rpm_sources {
                    for ((name, arch), evr) in &versions {
                        map.insert(format!("{src}:{name}:{arch}"), evr.clone());
                    }
                }
            }
        }
    }
    let pac_names: Vec<String> = items
        .iter()
        .filter(|i| i.source == "pacman")
        .map(|i| i.name.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !pac_names.is_empty() {
        let mut cmd = Command::new("pacman");
        cmd.arg("-Q").args(&pac_names);
        if let Ok(out) = cmd
            .env("LC_ALL", "C.UTF-8")
            .stdin(std::process::Stdio::null())
            .output()
            .await
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut parts = line.split_whitespace();
                if let (Some(name), Some(ver)) = (parts.next(), parts.next()) {
                    if is_valid_pacman_name(name) {
                        map.insert(format!("pacman:{name}"), ver.to_string());
                    }
                }
            }
        }
    }
    if items.iter().any(|i| i.source == "flatpak") {
        if let Ok(out) = Command::new("flatpak")
            .args([
                "list",
                "--columns=application,version,branch,arch,installation",
            ])
            .stdin(std::process::Stdio::null())
            .output()
            .await
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() >= 5 {
                    let id = format!("flatpak:{}:{}/{}/{}", f[4], f[0], f[3], f[2]);
                    map.insert(id, f[1].to_string());
                }
            }
        }
    }
    if items.iter().any(|i| i.source == "snap") {
        if let Ok(doc) = SnapdClient::default()
            .request("GET", "/v2/snaps", None, false)
            .await
        {
            if let Some(arr) = doc.get("result").and_then(|v| v.as_array()) {
                for s in arr {
                    if let (Some(n), Some(v)) = (
                        s.get("name").and_then(|x| x.as_str()),
                        s.get("version").and_then(|x| x.as_str()),
                    ) {
                        map.insert(format!("snap:{n}"), v.to_string());
                    }
                }
            }
        }
    }
    map
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelPolicy {
    TerminateChild,
    LetCommitFinish,
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::SeqCst))
}

const MAX_STDERR_TAIL_BYTES: usize = 8192;

fn append_bounded_stderr_tail(tail: &mut String, chunk: &[u8]) {
    if chunk.is_empty() {
        return;
    }
    let lossy = String::from_utf8_lossy(chunk);
    tail.push_str(&lossy);
    if tail.len() > MAX_STDERR_TAIL_BYTES {
        let mut cut = tail.len() - MAX_STDERR_TAIL_BYTES;
        while cut < tail.len() && !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail.drain(..cut);
    }
}

async fn terminate_and_reap(child: &mut tokio::process::Child) {
    if let Some(raw_pid) = child.id() {
        if let Some(pid) = rustix::process::Pid::from_raw(raw_pid as i32) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
    }
    let waited = tokio::time::timeout(Duration::from_millis(400), child.wait()).await;
    if waited.is_err() {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}

pub async fn stream_command_progress_with_timeout<F>(
    mut cmd: Command,
    source: &str,
    cancel: Option<&AtomicBool>,
    cancel_policy: CancelPolicy,
    timeout: Duration,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(UpdateProgress) + Send,
{
    use tokio::io::AsyncReadExt;

    cmd.kill_on_drop(cancel_policy == CancelPolicy::TerminateChild)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| AsusiusError::Backend(format!("{source} spawn failed: {e}")))?;
    let mut lines = child.stdout.take().map(|s| BufReader::new(s).lines());
    let mut stderr = child.stderr.take();
    let mut stderr_tail = String::new();
    let mut err_buf = [0u8; 4096];
    let mut cancel_noted = false;
    let mut last_stage = format!("Starting {source}");
    let deadline = tokio::time::Instant::now() + timeout;

    loop {
        if is_cancelled(cancel) {
            match cancel_policy {
                CancelPolicy::TerminateChild => {
                    terminate_and_reap(&mut child).await;
                    return Err(AsusiusError::Backend(format!("{source} cancelled")));
                }
                CancelPolicy::LetCommitFinish => {
                    if !cancel_noted {
                        cancel_noted = true;
                        last_stage = format!("Finishing active {source} step safely");
                        on_progress(UpdateProgress {
                            source: source.into(),
                            stage: last_stage.clone(),
                            fraction: 0.85,
                            line: "Cancellation requested — letting committed operation finish safely…".into(),
                        });
                    }
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            terminate_and_reap(&mut child).await;
            let tail_note = stderr_tail.trim();
            return Err(AsusiusError::Backend(if tail_note.is_empty() {
                format!("{source} timed out during stage: {last_stage}")
            } else {
                format!("{source} timed out during stage: {last_stage} ({tail_note})")
            }));
        }
        if lines.is_none() && stderr.is_none() {
            break;
        }
        let has_stdout = lines.is_some();
        let has_stderr = stderr.is_some();
        tokio::select! {
            res = async {
                match lines.as_mut() {
                    Some(rd) => rd.next_line().await,
                    None => std::future::pending().await,
                }
            }, if has_stdout => {
                match res {
                    Ok(Some(line)) => {
                        if !line.trim().is_empty() {
                            last_stage = line.clone();
                        }
                        on_progress(UpdateProgress {
                            source: source.into(),
                            stage: format!("Running {source}"),
                            fraction: 0.7,
                            line,
                        });
                    }
                    _ => {
                        lines = None;
                    }
                }
            }
            res = async {
                match stderr.as_mut() {
                    Some(se) => se.read(&mut err_buf).await,
                    None => std::future::pending().await,
                }
            }, if has_stderr => {
                match res {
                    Ok(0) | Err(_) => {
                        stderr = None;
                    }
                    Ok(n) => {
                        append_bounded_stderr_tail(&mut stderr_tail, &err_buf[..n]);
                    }
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(50)) => {}
        }
    }

    let status = match tokio::time::timeout_at(deadline, child.wait()).await {
        Ok(res) => res.map_err(|e| AsusiusError::Backend(format!("{source} wait failed: {e}")))?,
        Err(_) => {
            terminate_and_reap(&mut child).await;
            let tail_note = stderr_tail.trim();
            return Err(AsusiusError::Backend(if tail_note.is_empty() {
                format!("{source} timed out waiting for exit after stage: {last_stage}")
            } else {
                format!(
                    "{source} timed out waiting for exit after stage: {last_stage} ({tail_note})"
                )
            }));
        }
    };
    if !status.success() {
        let tail_note = stderr_tail.trim();
        return Err(AsusiusError::Backend(if tail_note.is_empty() {
            format!(
                "{source} exited with status {}",
                status.code().unwrap_or(-1)
            )
        } else {
            format!(
                "{source} exited with status {}: {tail_note}",
                status.code().unwrap_or(-1)
            )
        }));
    }
    Ok(())
}

async fn stream_command_progress<F>(
    cmd: Command,
    source: &str,
    cancel: Option<&AtomicBool>,
    cancel_policy: CancelPolicy,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(UpdateProgress) + Send,
{
    stream_command_progress_with_timeout(
        cmd,
        source,
        cancel,
        cancel_policy,
        Duration::from_secs(1800),
        on_progress,
    )
    .await
}

const PK_NON_RETRYABLE_ERROR_CODES: [u32; 7] = [
    5,  // PK_ERROR_ENUM_GPG_FAILURE
    13, // PK_ERROR_ENUM_NOT_AUTHORIZED
    15, // PK_ERROR_ENUM_DEP_RESOLUTION_FAILED
    16, // PK_ERROR_ENUM_TRANSACTION_CANCELLED
    25, // PK_ERROR_ENUM_NO_SPACE_ON_DEVICE
    44, // PK_ERROR_ENUM_MISSING_GPG_SIGNATURE
    46, // PK_ERROR_ENUM_CANNOT_GET_LOCK
];

const PK_MAX_ISOLATION_RETRIES: usize = 2;

fn item_base_and_arch(it: &UpdateItem) -> (String, String) {
    if it.source == "apt" {
        split_apt_pkg_arch(&it.name, it.extra.get("arch").and_then(|v| v.as_str()))
    } else {
        let base = it
            .extra
            .get("pkg_name")
            .and_then(|v| v.as_str())
            .unwrap_or(&it.name);
        let arch = it.extra.get("arch").and_then(|v| v.as_str()).unwrap_or("");
        (base.to_string(), arch.to_string())
    }
}

fn format_pk_error_with_recovery(
    sys_root: &Path,
    pk_source: &str,
    dpkg_unconfigured: &BTreeSet<String>,
    raw_msg: &str,
) -> String {
    let mut msg = raw_msg.to_string();
    if pk_source == "apt" {
        if !dpkg_unconfigured.is_empty() {
            let sample: Vec<&str> = dpkg_unconfigured
                .iter()
                .take(5)
                .map(String::as_str)
                .collect();
            msg.push_str(&format!(
                " — Interrupted package configuration detected ({} package(s): {}). Run in terminal: sudo dpkg --configure -a",
                dpkg_unconfigured.len(),
                sample.join(", ")
            ));
        }
    } else if let Some(hint) = distro_recovery_hint_for_error(sys_root, pk_source, &msg) {
        msg.push_str(&hint);
    }
    msg
}

fn partition_flatpak_refs(items: &[&UpdateItem]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut valid_ids = Vec::new();
    let mut refs = Vec::new();
    let mut invalid_ids = Vec::new();
    for item in items {
        let valid = item
            .extra
            .get("ref")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|r| {
                !r.is_empty() && !r.starts_with('-') && !r.chars().any(char::is_whitespace)
            });
        match valid {
            Some(r) => {
                valid_ids.push(item.id.clone());
                refs.push(r.to_string());
            }
            None => invalid_ids.push(item.id.clone()),
        }
    }
    (valid_ids, refs, invalid_ids)
}

#[allow(clippy::too_many_arguments)]
async fn apply_packagekit_items<F>(
    pk: &dyn PackageKitBackend,
    sys_root: &Path,
    items: &[&UpdateItem],
    dpkg_unconfigured: &BTreeSet<String>,
    install_with_deps_ids: &BTreeSet<String>,
    cancel: Option<&AtomicBool>,
    skipped_ids: &mut HashSet<String>,
    errors_by_id: &mut HashMap<String, String>,
    on_progress: &mut F,
) where
    F: FnMut(UpdateProgress) + Send,
{
    let pk_source = items.first().map(|i| i.source.as_str()).unwrap_or("apt");
    if is_cancelled(cancel) {
        for it in items {
            skipped_ids.insert(it.id.clone());
        }
        return;
    }

    let seen_pk_ids = match pk.get_updates(cancel).await {
        Ok(PkUpdatesList::Packages(list)) => list,
        Ok(PkUpdatesList::Cancelled) => {
            for it in items {
                skipped_ids.insert(it.id.clone());
            }
            return;
        }
        Err(e) => {
            let msg = format_pk_error_with_recovery(
                sys_root,
                pk_source,
                dpkg_unconfigured,
                &e.to_string(),
            );
            for it in items {
                if !skipped_ids.contains(&it.id) {
                    errors_by_id.insert(it.id.clone(), msg.clone());
                }
            }
            return;
        }
    };

    let (update_ids, install_ids) =
        classify_packagekit_pkg_ids(&seen_pk_ids, items, install_with_deps_ids);
    if update_ids.is_empty() && install_ids.is_empty() {
        let msg = format_pk_error_with_recovery(
            sys_root,
            pk_source,
            dpkg_unconfigured,
            "No matching updatable package IDs resolved via PackageKit",
        );
        for it in items {
            if !skipped_ids.contains(&it.id) {
                errors_by_id.insert(it.id.clone(), msg.clone());
            }
        }
        return;
    }

    let owner_items_for_pk = |pkg_id: &str| -> Vec<&UpdateItem> {
        let mut p = pkg_id.split(';');
        let pk_name = p.next().unwrap_or("");
        let _pk_ver = p.next();
        let pk_arch = p.next().unwrap_or("");
        items
            .iter()
            .copied()
            .filter(|it| {
                let (base, item_arch) = item_base_and_arch(it);
                base == pk_name
                    && (item_arch.is_empty() || pk_arch.is_empty() || pk_arch == item_arch)
            })
            .collect()
    };

    // Record per-item errors only for items omitted by GetUpdates so matched items still proceed.
    let matched_item_ids: HashSet<String> = update_ids
        .iter()
        .chain(install_ids.iter())
        .flat_map(|pid| owner_items_for_pk(pid))
        .map(|it| it.id.clone())
        .collect();
    for it in items {
        if !matched_item_ids.contains(&it.id) && !skipped_ids.contains(&it.id) {
            errors_by_id.insert(
                it.id.clone(),
                "Package was not offered by PackageKit GetUpdates; refresh package lists and try again".into(),
            );
        }
    }

    for (method, mut batch_pkg_ids) in [
        ("UpdatePackages", update_ids),
        ("InstallPackages", install_ids),
    ] {
        if batch_pkg_ids.is_empty() {
            continue;
        }
        let mut retries_used = 0usize;
        loop {
            if is_cancelled(cancel) {
                for pid in &batch_pkg_ids {
                    for it in owner_items_for_pk(pid) {
                        skipped_ids.insert(it.id.clone());
                    }
                }
                break;
            }
            match pk
                .run_transaction(method, &batch_pkg_ids, pk_source, cancel, on_progress)
                .await
            {
                Ok(PkTxResult::Success) => break,
                Ok(PkTxResult::Cancelled) => {
                    let msg = "PackageKit update cancelled".to_string();
                    for pid in &batch_pkg_ids {
                        for it in owner_items_for_pk(pid) {
                            if !skipped_ids.contains(&it.id) {
                                errors_by_id.insert(it.id.clone(), msg.clone());
                            }
                        }
                    }
                    break;
                }
                Ok(PkTxResult::Error { code, detail }) => {
                    let formatted = format_pk_error_with_recovery(
                        sys_root,
                        pk_source,
                        dpkg_unconfigured,
                        &detail,
                    );
                    let failed_hosts = extract_failed_apt_hosts(&detail);
                    let can_retry = retries_used < PK_MAX_ISOLATION_RETRIES
                        && !PK_NON_RETRYABLE_ERROR_CODES.contains(&code)
                        && !failed_hosts.is_empty();
                    if can_retry {
                        let failing_bases: HashSet<String> = batch_pkg_ids
                            .iter()
                            .filter(|pid| {
                                owner_items_for_pk(pid).iter().any(|it| {
                                    failed_hosts.iter().any(|h| item_matches_repo_host(it, h))
                                })
                            })
                            .filter_map(|pid| pid.split(';').next().map(ToString::to_string))
                            .collect();
                        let (isolated, remaining): (Vec<String>, Vec<String>) =
                            batch_pkg_ids.iter().cloned().partition(|pid| {
                                let name = pid.split(';').next().unwrap_or("");
                                failing_bases.contains(name)
                            });
                        if !isolated.is_empty() && !remaining.is_empty() {
                            for pid in &isolated {
                                for it in owner_items_for_pk(pid) {
                                    if !skipped_ids.contains(&it.id) {
                                        errors_by_id.insert(it.id.clone(), formatted.clone());
                                    }
                                }
                            }
                            on_progress(UpdateProgress {
                                source: pk_source.into(),
                                stage: "Retrying reachable packages".into(),
                                fraction: 0.15,
                                line: format!(
                                    "Skipping {} package(s) from {} and retrying {} remaining…",
                                    isolated.len(),
                                    failed_hosts.join(", "),
                                    remaining.len()
                                ),
                            });
                            batch_pkg_ids = remaining;
                            retries_used += 1;
                            continue;
                        }
                    }
                    for pid in &batch_pkg_ids {
                        for it in owner_items_for_pk(pid) {
                            if !skipped_ids.contains(&it.id) {
                                errors_by_id.insert(it.id.clone(), formatted.clone());
                            }
                        }
                    }
                    break;
                }
                Err(e) => {
                    let formatted = format_pk_error_with_recovery(
                        sys_root,
                        pk_source,
                        dpkg_unconfigured,
                        &e.to_string(),
                    );
                    for pid in &batch_pkg_ids {
                        for it in owner_items_for_pk(pid) {
                            if !skipped_ids.contains(&it.id) {
                                errors_by_id.insert(it.id.clone(), formatted.clone());
                            }
                        }
                    }
                    break;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic FakeUpdatesRunner for tests & ASUSIUS_FAKE_WORLD
// ---------------------------------------------------------------------------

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
        let checked_ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
            - 600.0;
        Self {
            report: Mutex::new(UpdatesReport {
                checked_ts,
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
                metadata_refreshed: false,
                metadata_refresh_note: None,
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
                        requested_version: item.available.clone(),
                        reported_version: item.available.clone(),
                        observed_version: item.current.clone(),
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
                        requested_version: item.available.clone(),
                        reported_version: None,
                        observed_version: item.current.clone(),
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
                        requested_version: item.available.clone(),
                        reported_version: item.available.clone(),
                        observed_version: item.available.clone(),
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

#[cfg(test)]
mod audit_regression_tests {
    use super::*;

    #[test]
    fn contains_host_boundary_handles_multibyte_utf8_without_panic() {
        assert!(!contains_host_boundary("abécd", "é"));
        assert!(contains_host_boundary("https://é/pool", "é"));
    }

    #[test]
    fn parse_apt_sim_output_marks_removals_as_waiting_conflict() {
        let sim = "\
The following packages will be REMOVED:
  old-pkg*
Inst risky-pkg [1.0] (2.0 Ubuntu:24.04/noble [amd64])
Remv old-pkg [1.0]
";
        let holds = BTreeSet::new();
        let safe = BTreeSet::new();
        let items = parse_apt_sim_output(sim, &holds, Some(&safe));
        assert_eq!(items.len(), 1);
        assert!(item_is_waiting(&items[0]), "removal update must wait");
        assert_eq!(
            items[0]
                .extra
                .get("blocker")
                .and_then(|b| b.get("blocker"))
                .and_then(|v| v.as_str()),
            Some("conflict")
        );
    }

    #[test]
    fn partition_flatpak_refs_flags_invalid_items_in_mixed_batch() {
        let mk = |id: &str, r: Option<&str>| {
            let mut extra = BTreeMap::new();
            if let Some(rv) = r {
                extra.insert("ref".into(), serde_json::Value::String(rv.into()));
            }
            UpdateItem {
                id: id.into(),
                source: "flatpak".into(),
                name: id.into(),
                current: Some("1.0".into()),
                available: Some("1.1".into()),
                size: None,
                security: false,
                description: String::new(),
                needs_reboot: false,
                apply_method: "flatpak".into(),
                kind: String::new(),
                extra,
            }
        };
        let a = mk("fp:good", Some("org.example.App"));
        let b = mk("fp:flag", Some("--system"));
        let c = mk("fp:missing", None);
        let (valid_ids, refs, invalid) = partition_flatpak_refs(&[&a, &b, &c]);
        assert_eq!(valid_ids, vec!["fp:good".to_string()]);
        assert_eq!(refs, vec!["org.example.App".to_string()]);
        assert_eq!(
            invalid,
            vec!["fp:flag".to_string(), "fp:missing".to_string()]
        );
        let mut errors_by_id = BTreeMap::new();
        for id in invalid {
            errors_by_id.insert(id, "missing or invalid Flatpak ref".to_string());
        }
        for id in &valid_ids {
            errors_by_id.insert(id.clone(), "flatpak failed".to_string());
        }
        assert_eq!(
            errors_by_id.get("fp:good").map(String::as_str),
            Some("flatpak failed")
        );
        assert_eq!(
            errors_by_id.get("fp:flag").map(String::as_str),
            Some("missing or invalid Flatpak ref")
        );
        assert_eq!(
            errors_by_id.get("fp:missing").map(String::as_str),
            Some("missing or invalid Flatpak ref")
        );
    }
}
