// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use asusius_sys::apt_preflight::{discover_apt_origins, probe_origins, ProxyConfig};
use asusius_sys::changelog::{is_valid_package_name, summarize_changelog_lines};
use asusius_sys::sysfs::SysfsBackend;
use asusius_sys::updates_runner::{
    default_updates_history_path, read_updates_cache, write_updates_cache, ApplySelection,
    FakeUpdatesRunner, SystemUpdatesRunner, UpdatesHistoryStore, UpdatesReport, UpdatesRunner,
};
use clap::{Args, Subcommand};
use serde_json::json;

use crate::parse_since_window;

#[derive(Args, Debug)]
pub struct UpdatesArgs {
    #[command(subcommand)]
    pub sub: Option<UpdatesSub>,
}

#[derive(Subcommand, Debug)]
pub enum UpdatesSub {
    /// Show pending updates from cache (or run a fresh check with --check)
    List {
        #[arg(long)]
        check: bool,
    },
    /// Probe APT HTTP/HTTPS repository reachability
    Preflight {
        #[arg(long, default_value_t = 5)]
        timeout: u64,
    },
    /// Check all configured update sources and refresh the cache
    Check {
        /// Force metadata refresh (apt/flatpak/fwupd) before checking
        #[arg(long)]
        refresh: bool,
        /// Skip unreachable APT origins reported by preflight
        #[arg(long)]
        skip_unreachable: bool,
    },
    /// Refresh package/firmware metadata and re-check
    Refresh {
        #[arg(long)]
        source: Vec<String>,
    },
    /// Inspect package changelog
    Changelog { pkg: String },
    /// Apply pending updates using the unified update runner
    Apply {
        #[arg(long)]
        security_only: bool,
        #[arg(long)]
        source: Vec<String>,
        #[arg(long)]
        id: Vec<String>,
        #[arg(long = "exclude-repo")]
        exclude_repo: Vec<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        yes: bool,
    },
    /// Inspect past update runs from persistent history
    History {
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

fn norm_source(s: &str) -> String {
    let low = s.to_ascii_lowercase();
    if low == "firmware" {
        "fwupd".into()
    } else {
        low
    }
}

fn format_report_text(rep: &UpdatesReport) -> String {
    let mut lines = vec![format!(
        "{} updates available ({} security) · {} source(s)",
        rep.update_count(),
        rep.security_count(),
        rep.sources.len()
    )];
    for src in &rep.sources {
        for it in &src.items {
            let tag = if it.security { "[SEC]" } else { "[UPD]" };
            lines.push(format!(
                "{tag} {:<8} {:<28} {} -> {}",
                it.source,
                it.name,
                it.current.as_deref().unwrap_or("–"),
                it.available.as_deref().unwrap_or("?")
            ));
        }
    }
    for diag in asusius_sys::updates_runner::report_recovery_diagnostics(rep) {
        lines.push(format!("[RECOVERY] {}: {}", diag.title, diag.command));
    }
    lines.join("\n")
}

pub fn run_updates(args: UpdatesArgs, sysfs: &SysfsBackend, as_json: bool) -> (i32, String) {
    let sub = args.sub.unwrap_or(UpdatesSub::List { check: false });
    match sub {
        UpdatesSub::List { check } => {
            if check {
                return run_updates(
                    UpdatesArgs {
                        sub: Some(UpdatesSub::Check {
                            refresh: false,
                            skip_unreachable: false,
                        }),
                    },
                    sysfs,
                    as_json,
                );
            }
            let cached = if sysfs.is_fake() {
                None
            } else {
                read_updates_cache()
            };
            match cached {
                Some(rep) => (
                    0,
                    if as_json {
                        serde_json::to_string_pretty(&rep).unwrap_or_default()
                    } else {
                        format_report_text(&rep)
                    },
                ),
                None => (
                    0,
                    if as_json {
                        "null".into()
                    } else {
                        "No cached update report yet. Run `asusius updates check`.".into()
                    },
                ),
            }
        }
        UpdatesSub::Preflight { timeout } => {
            let origins = discover_apt_origins(sysfs.root());
            let proxy = ProxyConfig::from_root_and_env(sysfs.root());
            let dur = Duration::from_secs(timeout.clamp(1, 30));
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => return (1, format!("error: runtime failed: {e}")),
            };
            let results = rt.block_on(probe_origins(&origins, &proxy, dur));
            let out = if as_json {
                serde_json::to_string_pretty(&results).unwrap_or_default()
            } else if results.is_empty() {
                "No HTTP/HTTPS APT repositories found.".into()
            } else {
                results
                    .iter()
                    .map(|r| {
                        let status = if r.reachable { "OK" } else { "UNREACHABLE" };
                        format!(
                            "[{status:<11}] {:>4}ms  {}  {}",
                            r.latency_ms,
                            r.origin_url,
                            r.error.as_deref().unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (0, out)
        }
        UpdatesSub::Check {
            refresh,
            skip_unreachable,
        } => {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => return (1, format!("error: runtime failed: {e}")),
            };
            let rep = if sysfs.is_fake() {
                rt.block_on(FakeUpdatesRunner::default().check(sysfs.root()))
            } else {
                rt.block_on(SystemUpdatesRunner::default().check_with_options(
                    sysfs.root(),
                    refresh,
                    skip_unreachable,
                ))
            };
            let rep = match rep {
                Ok(r) => r,
                Err(e) => return (1, format!("error: {e}")),
            };
            if !sysfs.is_fake() {
                let _ = write_updates_cache(&rep);
            }
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&rep).unwrap_or_default()
                } else {
                    format_report_text(&rep)
                },
            )
        }
        UpdatesSub::Refresh { source } => {
            let wanted: Vec<String> = source.iter().map(|s| norm_source(s)).collect();
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => return (1, format!("error: runtime failed: {e}")),
            };
            let rep = if sysfs.is_fake() {
                rt.block_on(FakeUpdatesRunner::default().check(sysfs.root()))
            } else {
                rt.block_on(SystemUpdatesRunner::default().check_with_options(
                    sysfs.root(),
                    true,
                    false,
                ))
            };
            match rep {
                Ok(r) => {
                    if !sysfs.is_fake() {
                        let _ = write_updates_cache(&r);
                    }
                    let payload = json!({
                        "refreshed": if wanted.is_empty() { vec!["apt", "flatpak", "fwupd"] } else { wanted.iter().map(String::as_str).collect() },
                        "updates": r.update_count(),
                    });
                    (
                        0,
                        if as_json {
                            serde_json::to_string_pretty(&payload).unwrap_or_default()
                        } else {
                            format_report_text(&r)
                        },
                    )
                }
                Err(e) => (1, format!("error: {e}")),
            }
        }
        UpdatesSub::Changelog { pkg } => {
            if !is_valid_package_name(&pkg) {
                return (1, format!("error: invalid package name '{pkg}'"));
            }
            let text = if sysfs.is_fake() {
                format!(
                    "{pkg} (fake-version) unstable; urgency=low\n  * Simulated changelog entry."
                )
            } else {
                let out = Command::new("apt-get")
                    .args(["changelog", &pkg])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                    .unwrap_or_default();
                if out.is_empty() {
                    format!("No changelog available for '{pkg}'.")
                } else {
                    summarize_changelog_lines(&out, 40)
                }
            };
            (
                0,
                if as_json {
                    serde_json::to_string_pretty(&json!({"package": pkg, "changelog": text}))
                        .unwrap_or_default()
                } else {
                    text
                },
            )
        }
        UpdatesSub::Apply {
            security_only,
            source,
            id,
            exclude_repo,
            dry_run,
            yes,
        } => {
            if !dry_run && !yes {
                return (
                    1,
                    "error: pass --yes to apply updates or --dry-run to preview".into(),
                );
            }
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => return (1, format!("error: runtime failed: {e}")),
            };
            let fake = sysfs.is_fake();
            let rep = if fake {
                rt.block_on(FakeUpdatesRunner::default().check(sysfs.root()))
            } else {
                rt.block_on(SystemUpdatesRunner::default().check_with_options(
                    sysfs.root(),
                    false,
                    false,
                ))
            };
            let rep = match rep {
                Ok(r) => r,
                Err(e) => return (1, format!("error: {e}")),
            };
            let srcs_norm: Vec<String> = source.iter().map(|s| norm_source(s)).collect();
            let mut sel = ApplySelection {
                excluded_repos: exclude_repo.into_iter().collect(),
                dry_run,
                ..Default::default()
            };
            for src in &rep.sources {
                for it in &src.items {
                    let match_sec = !security_only || it.security;
                    let match_src =
                        srcs_norm.is_empty() || srcs_norm.iter().any(|s| s == &it.source);
                    let match_id = id.is_empty() || id.iter().any(|want| want == &it.id);
                    if !match_sec || !match_src || !match_id {
                        sel.excluded_ids.insert(it.id.clone());
                    }
                }
            }
            let rec = if fake {
                rt.block_on(FakeUpdatesRunner::default().apply(&rep, &sel))
            } else {
                rt.block_on(SystemUpdatesRunner::default().apply_with_progress(
                    &rep,
                    &sel,
                    None,
                    |_| {},
                ))
            };
            match rec {
                Ok(rec) => {
                    if !dry_run && !fake {
                        let runner = SystemUpdatesRunner::default();
                        match rt.block_on(runner.check_with_options(sysfs.root(), false, false)) {
                            Ok(fresh) => {
                                let _ = write_updates_cache(&fresh);
                            }
                            Err(_) => {
                                let pruned =
                                    asusius_sys::updates_runner::prune_installed_from_report(
                                        &rep, &rec,
                                    );
                                let _ = write_updates_cache(&pruned);
                            }
                        }
                    }
                    let out = if as_json {
                        serde_json::to_string_pretty(&rec).unwrap_or_default()
                    } else if dry_run {
                        format!("Dry run: {} update(s) selected", rec.items.len())
                    } else {
                        format!(
                            "Applied/checked {} update(s); reboot={}",
                            rec.items.len(),
                            rec.reboot_required
                        )
                    };
                    (0, out)
                }
                Err(e) => (1, format!("error: {e}")),
            }
        }
        UpdatesSub::History {
            since,
            source,
            limit,
        } => {
            let store = UpdatesHistoryStore::new(default_updates_history_path());
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let cutoff = since
                .as_deref()
                .and_then(parse_since_window)
                .map(|w| now - w);
            let src_norm = source.as_deref().map(norm_source);
            let mut runs = store.read(src_norm.as_deref(), cutoff);
            runs.truncate(limit);
            let out = if as_json {
                serde_json::to_string_pretty(&runs).unwrap_or_default()
            } else if runs.is_empty() {
                "No update runs recorded yet.".into()
            } else {
                runs.iter()
                    .map(|r| {
                        format!(
                            "{:.0}  {:<10}  {} item(s)  {} diff(s){}",
                            r.started_ts,
                            r.trigger,
                            r.items.len(),
                            r.diffs.len(),
                            if r.reboot_required { " [reboot]" } else { "" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (0, out)
        }
    }
}
