// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Updates & Maintenance page: cached updates.json with 6h stale auto-check,
//! top Reboot banner, hero card, persisted settings, per-source PreferencesGroups
//! with ExpanderRow details/blockers/CVEs/changelog, pre-apply confirmation +
//! battery safety gate, collapsible live progress panel, VersionDiffs, and
//! filterable History.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Stdio;
use std::rc::Rc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use asusius_core::config::{config_path, AppConfig, ConfigPatch};
use asusius_core::models::{
    extract_security_advisories, SecurityAdvisory, SourceResult, UpdateItem,
};
use asusius_sys::sampler::TelemetrySnapshot;
use asusius_sys::updates_runner::{
    item_is_waiting, item_matches_repo_host, item_repo, item_unreachable_host, read_updates_cache,
    ApplySelection, UpdateProgress, UpdateRunItem, UpdateRunRecord, UpdatesReport, VersionDiff,
};
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use gtk4::{gdk, gio};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    a11y_name, action_button, confirm_dialog, esc, info_row, pill_label, set_pill_tone,
    widen_clamp, wrap_group_title, PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::fmt_duration;

const INITIAL_ROWS: usize = 25;
const HISTORY_INITIAL_ITEMS: usize = 25;
const STALE_H: f64 = 6.0;
const FIRMWARE_MIN_BATTERY: u8 = 30;
const TICK_MS: u64 = 250;

/// Extract unconfigured / half-configured dpkg package names stored on the APT source.
pub fn report_dpkg_unconfigured(rep: &UpdatesReport) -> Vec<String> {
    rep.sources
        .iter()
        .filter(|s| s.source == "apt")
        .flat_map(|s| {
            s.info
                .get("dpkg_unconfigured")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(ToString::to_string))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Return unified recovery diagnostics across APT and non-APT package managers.
pub fn report_recovery_diagnostics(
    rep: &UpdatesReport,
) -> Vec<asusius_sys::updates_runner::PackageRecoveryDiagnostic> {
    asusius_sys::updates_runner::report_recovery_diagnostics(rep)
}

/// Remove any diff row whose package ID is still listed as an actionable pending update
/// targeting the same `after` version, preventing duplicate "Updated" + "Pending" display.
pub fn reconcile_diffs_against_report(
    diffs: &[VersionDiff],
    rep: Option<&UpdatesReport>,
) -> Vec<VersionDiff> {
    let Some(report) = rep else {
        return diffs.to_vec();
    };
    let pending_targets: BTreeSet<(String, Option<String>)> = report
        .items()
        .into_iter()
        .filter(|it| item_counts(it))
        .map(|it| {
            let key = if it.source == "apt" {
                asusius_sys::updates_runner::canonical_apt_item_id(
                    &it.id,
                    it.extra.get("arch").and_then(|v| v.as_str()),
                )
            } else {
                it.id.clone()
            };
            (key, it.available.clone())
        })
        .collect();
    diffs
        .iter()
        .filter(|d| {
            let key = if d.id.starts_with("apt:") {
                asusius_sys::updates_runner::canonical_apt_item_id(&d.id, None)
            } else {
                d.id.clone()
            };
            !pending_targets.contains(&(key, d.after.clone()))
        })
        .cloned()
        .collect()
}

pub fn truncate_history_text(s: &str, max_chars: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if max_chars == 0 || collapsed.is_empty() {
        return String::new();
    }
    let mut chars = collapsed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", prefix.trim_end())
    } else {
        prefix
    }
}

pub fn shared_run_error(items: &[UpdateRunItem]) -> Option<String> {
    let mut common: Option<&str> = None;
    let mut err_count = 0usize;
    for it in items {
        let Some(raw) = it.error.as_deref() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        err_count += 1;
        match common {
            None => common = Some(trimmed),
            Some(prev) if prev == trimmed => {}
            Some(_) => return None,
        }
    }
    if err_count >= 2 {
        common.map(str::to_string)
    } else {
        None
    }
}

const SOURCE_ORDER: &[&str] = &[
    "apt", "dnf", "pacman", "zypper", "snap", "flatpak", "fwupd", "firmware", "system", "repos",
];

const HIST_SOURCES: &[&str] = &["apt", "snap", "flatpak", "fwupd", "system"];

const FIRMWARE_WARNING: &str =
    "Keep the charger connected and do not turn the laptop off while firmware updates install.";

pub fn format_unreachable_repos_label(count: usize) -> String {
    if count == 1 {
        "1 repo unreachable".into()
    } else {
        format!("{count} repos unreachable")
    }
}

pub fn items_outside_repos(
    report: &UpdatesReport,
    failed_repos: &[String],
    security_only: bool,
) -> (Vec<UpdateItem>, BTreeSet<String>) {
    let mut retry_items = Vec::new();
    let mut excluded_ids = BTreeSet::new();
    for item in report.items() {
        if !item_selectable(item) {
            continue;
        }
        let from_failed = failed_repos
            .iter()
            .any(|host| item_matches_repo_host(item, host));
        if from_failed {
            excluded_ids.insert(item.id.clone());
        } else if !security_only || item.security {
            retry_items.push(item.clone());
        }
    }
    (retry_items, excluded_ids)
}

pub fn toggle_item_selection(excluded: &mut BTreeSet<String>, id: &str, selected: bool) {
    if selected {
        excluded.remove(id);
    } else {
        excluded.insert(id.to_string());
    }
}

pub fn toggle_repo_selection(excluded_repos: &mut BTreeSet<String>, repo: &str, selected: bool) {
    if selected {
        excluded_repos.remove(repo);
    } else {
        excluded_repos.insert(repo.to_string());
    }
}

pub fn count_selected_and_security(
    report: &UpdatesReport,
    sel: &ApplySelection,
) -> (usize, usize, usize) {
    let selected_items = asusius_sys::updates_runner::filter_selected_items(report, sel);
    let sec = selected_items.iter().filter(|i| i.security).count();
    let waiting = report
        .items()
        .into_iter()
        .filter(|i| item_is_waiting(i))
        .count();
    (selected_items.len(), sec, waiting)
}

fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn source_title(source: &str) -> &str {
    match source {
        "apt" => "System packages",
        "dnf" => "System packages (DNF)",
        "pacman" => "System packages (pacman)",
        "zypper" => "System packages (zypper)",
        "snap" => "Snaps",
        "flatpak" => "Flatpak apps",
        "fwupd" | "firmware" => "Firmware",
        "system" => "Restart needed",
        "repos" => "Asusius & Bordeaux GNOME",
        _ => source,
    }
}

fn source_icon(source: &str) -> &'static str {
    match source {
        "apt" | "dnf" | "pacman" | "zypper" => "package-x-generic-symbolic",
        "snap" | "flatpak" => "application-x-addon-symbolic",
        "fwupd" | "firmware" => "application-x-firmware-symbolic",
        "system" => "system-reboot-symbolic",
        "repos" => "folder-symbolic",
        _ => "emblem-synchronizing-symbolic",
    }
}

fn human_size(bytes: u64) -> String {
    let mut v = bytes as f64;
    for unit in ["B", "kB", "MB", "GB"] {
        let dec = if unit == "B" || unit == "kB" { 0 } else { 1 };
        if v.abs() < 1000.0 || unit == "GB" {
            return format!("{v:.dec$} {unit}");
        }
        v /= 1000.0;
    }
    format!("{bytes} B")
}

fn age_text(ts: f64, now: f64) -> String {
    if ts <= 0.0 || !ts.is_finite() {
        return "never".into();
    }
    let s = (now - ts).max(0.0);
    if s < 60.0 {
        return "just now".into();
    }
    for (unit, size) in [("day", 86400.0), ("hour", 3600.0), ("minute", 60.0)] {
        if s >= size {
            let n = (s / size).floor() as u64;
            return format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
        }
    }
    "just now".into()
}

fn fmt_local_hm(ts: f64) -> String {
    if ts <= 0.0 || !ts.is_finite() {
        return "–".into();
    }
    glib::DateTime::from_unix_local(ts.round() as i64)
        .ok()
        .and_then(|dt| dt.format("%Y-%m-%d %H:%M").ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "–".into())
}

fn item_subtitle(i: &UpdateItem) -> String {
    let mut parts = Vec::new();
    if i.current.is_some() || i.available.is_some() {
        parts.push(format!(
            "{} › {}",
            i.current.as_deref().unwrap_or("?"),
            i.available.as_deref().unwrap_or("?")
        ));
    }
    if let Some(sz) = i.size.filter(|&s| s > 0) {
        parts.push(human_size(sz));
    }
    if i.extra
        .get("held")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        parts.push("held back".into());
    }
    parts.join(" · ")
}

fn source_caption(src: &SourceResult, now: f64) -> String {
    let mut bits = Vec::new();
    if let Some(ts) = src
        .info
        .get("lists_refreshed_ts")
        .or_else(|| src.info.get("lists_mtime"))
        .and_then(|v| v.as_f64())
    {
        bits.push(format!("Package lists refreshed {}", age_text(ts, now)));
    }
    if let Some(ts) = src.info.get("metadata_ts").and_then(|v| v.as_f64()) {
        bits.push(format!("Firmware metadata from {}", age_text(ts, now)));
    }
    if (src.source == "fwupd" || src.source == "firmware")
        && src.info.get("updatable").and_then(|v| v.as_u64()).is_some()
    {
        let n_up = src
            .info
            .get("updatable")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        bits.push(format!(
            "{n_up} updatable device{}",
            if n_up == 1 { "" } else { "s" }
        ));
    }
    bits.join(" · ")
}

fn item_counts(i: &UpdateItem) -> bool {
    i.apply_method != "reboot" && !item_is_waiting(i)
}

fn item_selectable(i: &UpdateItem) -> bool {
    item_counts(i) && !matches!(i.apply_method.as_str(), "reboot" | "git" | "none")
}

fn software_available() -> bool {
    if std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
        || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some()
    {
        return true;
    }
    if gio::DesktopAppInfo::new("org.gnome.Software.desktop").is_some() {
        return true;
    }
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .any(|dir| Path::new(&dir).join("gnome-software").is_file())
        })
        .unwrap_or(false)
}

fn launch_gnome_software() -> Result<String, String> {
    if std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
        || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some()
    {
        return Ok("Opened GNOME Software (simulated)".into());
    }
    match std::process::Command::new("gnome-software")
        .args(["--mode", "updates"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(_) => Ok("Opening GNOME Software…".into()),
        Err(e) => {
            if let Some(dinfo) = gio::DesktopAppInfo::new("org.gnome.Software.desktop") {
                dinfo
                    .launch(&[], gio::AppLaunchContext::NONE)
                    .map(|()| "Opening GNOME Software…".into())
                    .map_err(|le| format!("Could not launch GNOME Software: {le}"))
            } else {
                Err(format!("Could not launch GNOME Software: {e}"))
            }
        }
    }
}

fn copy_to_clipboard(text: &str, toast: &Rc<dyn Fn(&str)>) {
    if let Some(disp) = gdk::Display::default() {
        disp.clipboard().set_text(text);
        toast("Command copied");
    } else {
        toast("Clipboard unavailable");
    }
}

pub fn filter_items_security(items: &[UpdateItem], security_only: bool) -> Vec<&UpdateItem> {
    items
        .iter()
        .filter(|i| !security_only || i.security)
        .collect()
}

pub fn format_update_manifest_json(rep: &UpdatesReport) -> String {
    let items: Vec<serde_json::Value> = rep
        .items()
        .into_iter()
        .map(|i| {
            serde_json::json!({
                "id": i.id,
                "source": i.source,
                "name": i.name,
                "current": i.current,
                "available": i.available,
                "security": i.security,
                "kind": i.kind,
                "cves": i.extra.get("cves").cloned().unwrap_or_else(|| serde_json::json!([])),
                "needs_reboot": i.needs_reboot,
            })
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "checked_ts": rep.checked_ts,
        "total_updates": rep.update_count(),
        "security_updates": rep.security_count(),
        "reboot_required": rep.reboot_required,
        "reboot_reasons": rep.reboot_reasons,
        "items": items,
    }))
    .unwrap_or_default()
}

fn blocker_tone(code: &str) -> &'static str {
    match code {
        "needs-new" => "warn",
        "conflict" => "err",
        _ => "dim",
    }
}

fn blocker_short(code: &str) -> &'static str {
    match code {
        "held" => "Held",
        "held-dependency" => "Held dep.",
        "phased" => "Phased",
        "needs-new" => "Needs new",
        "conflict" => "Conflict",
        _ => "Kept back",
    }
}

struct ProgSourceRow {
    phase: gtk4::Label,
    bar: gtk4::ProgressBar,
}

struct SharedState {
    report: Option<UpdatesReport>,
    selection: ApplySelection,
    config: AppConfig,
    history: Vec<UpdateRunRecord>,
    history_loaded: bool,
    hist_filter: Option<String>,
    last_diffs: Vec<VersionDiff>,
    last_apply_error: Option<String>,
    last_failed_repos: Vec<String>,
    last_telemetry: Option<TelemetrySnapshot>,
    security_only: bool,
    shown: bool,
    busy: bool,
    checked_initial: bool,
    breakpoint_level: u8,
    prog_running: bool,
    prog_started: Option<Instant>,
    prog_lines: Vec<String>,
    prog_sources: BTreeMap<String, ProgSourceRow>,
    show_all_sources: BTreeSet<String>,
}

struct UiRefs {
    ctx: PageContext,
    prefs: adw::PreferencesPage,
    banner: adw::Banner,
    hero_box: gtk4::Box,
    hero_icon: gtk4::Image,
    hero_title: gtk4::Label,
    hero_sub: gtk4::Label,
    btns_box: gtk4::Box,
    spinner: gtk4::Spinner,
    check_btn: adw::SplitButton,
    filter_g: adw::PreferencesGroup,
    all_filter_btn: gtk4::ToggleButton,
    sec_filter_btn: gtk4::ToggleButton,
    filter_guard: Rc<Cell<bool>>,
    action_bar: gtk4::Box,
    sel_summary_lbl: gtk4::Label,
    all_btn: gtk4::Button,
    auto_row: adw::ActionRow,
    auto_switch: gtk4::Switch,
    skip_switch: gtk4::Switch,
    quiet_cfg: Rc<Cell<bool>>,
    progress_g: adw::PreferencesGroup,
    progress_rev: gtk4::Revealer,
    prog_spinner: gtk4::Spinner,
    prog_title: gtk4::Label,
    prog_time: gtk4::Label,
    cancel_btn: gtk4::Button,
    prog_overall: gtk4::ProgressBar,
    prog_rows_box: gtk4::Box,
    prog_log: gtk4::Label,
    prog_log_sw: gtk4::ScrolledWindow,
    dynamic_groups: Vec<adw::PreferencesGroup>,
    history_group: Option<adw::PreferencesGroup>,
    apt_probe_pill: Option<gtk4::Label>,
    prog_timer: Option<glib::SourceId>,
    state: Rc<RefCell<SharedState>>,
}

pub struct UpdatesPage {
    root: gtk4::Box,
    ui: Rc<RefCell<UiRefs>>,
}

impl UpdatesPage {
    pub fn new(ctx: PageContext) -> Self {
        let cfg = AppConfig::load(Some(&config_path())).unwrap_or_default();
        let initial_skip = cfg.updates.skip_unreachable;
        let initial_tele = ctx.hub.latest_telemetry();

        let state = Rc::new(RefCell::new(SharedState {
            report: None,
            selection: ApplySelection {
                skip_unreachable_repos: initial_skip,
                ..ApplySelection::default()
            },
            config: cfg.clone(),
            history: Vec::new(),
            history_loaded: false,
            hist_filter: None,
            last_diffs: Vec::new(),
            last_apply_error: None,
            last_failed_repos: Vec::new(),
            last_telemetry: initial_tele,
            security_only: false,
            shown: false,
            busy: false,
            checked_initial: false,
            breakpoint_level: 0,
            prog_running: false,
            prog_started: None,
            prog_lines: Vec::new(),
            prog_sources: BTreeMap::new(),
            show_all_sources: BTreeSet::new(),
        }));

        // Top Reboot Banner
        let banner = adw::Banner::new("");
        banner.set_revealed(false);
        banner.set_button_label(Some("Restart…"));

        // Hero group
        let hero_g = adw::PreferencesGroup::new();
        let hero_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 16);
        hero_box.set_margin_bottom(4);
        let hero_icon = gtk4::Image::from_icon_name("software-update-available-symbolic");
        hero_icon.set_pixel_size(48);
        hero_icon.add_css_class("update-hero-icon");
        hero_box.append(&hero_icon);

        let titles = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        titles.set_hexpand(true);
        titles.set_valign(gtk4::Align::Center);
        let hero_title = gtk4::Label::new(Some("Updates"));
        hero_title.add_css_class("hero-heading");
        hero_title.set_xalign(0.0);
        hero_title.set_wrap(true);
        hero_title.set_wrap_mode(pango::WrapMode::WordChar);
        let hero_sub = gtk4::Label::new(Some("Loading cached update status…"));
        hero_sub.add_css_class("section-caption");
        hero_sub.set_xalign(0.0);
        hero_sub.set_wrap(true);
        hero_sub.set_wrap_mode(pango::WrapMode::WordChar);
        titles.append(&hero_title);
        titles.append(&hero_sub);
        hero_box.append(&titles);

        let btns_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        btns_box.set_valign(gtk4::Align::Center);
        btns_box.set_halign(gtk4::Align::End);
        let btns_secondary = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        btns_secondary.set_valign(gtk4::Align::Center);
        let spinner = gtk4::Spinner::new();
        spinner.set_visible(false);
        btns_secondary.append(&spinner);
        let check_menu = gio::Menu::new();
        check_menu.append(
            Some("Force refresh package lists"),
            Some("updates.force-refresh"),
        );
        let check_extra = gio::Menu::new();
        check_extra.append(
            Some("Export available updates"),
            Some("updates.export-updates"),
        );
        check_extra.append(Some("Open in Software"), Some("updates.open-software"));
        check_menu.append_section(None, &check_extra);
        let check_btn = adw::SplitButton::new();
        let check_inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        check_inner.append(&gtk4::Image::from_icon_name("system-search-symbolic"));
        check_inner.append(&gtk4::Label::new(Some("Check for updates")));
        check_btn.set_child(Some(&check_inner));
        check_btn.set_menu_model(Some(&check_menu));
        check_btn.set_tooltip_text(Some(
            "Refresh package lists and check all sources for updates",
        ));
        check_btn.set_valign(gtk4::Align::Center);
        btns_secondary.append(&check_btn);
        btns_box.append(&btns_secondary);
        hero_box.append(&btns_box);
        hero_g.add(&hero_box);

        // Collapsible Progress Panel
        let progress_g = adw::PreferencesGroup::new();
        progress_g.set_visible(false);
        let progress_rev = gtk4::Revealer::new();
        progress_rev.set_reveal_child(false);
        progress_rev.set_transition_type(gtk4::RevealerTransitionType::SlideDown);

        let card = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        card.set_margin_top(6);
        card.set_margin_bottom(10);
        card.add_css_class("card");

        let card_pad = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        card_pad.set_margin_top(12);
        card_pad.set_margin_bottom(12);
        card_pad.set_margin_start(14);
        card_pad.set_margin_end(14);

        let prog_head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let prog_spinner = gtk4::Spinner::new();
        prog_spinner.set_valign(gtk4::Align::Center);
        prog_head.append(&prog_spinner);
        let prog_title = gtk4::Label::new(Some("Installing updates"));
        prog_title.add_css_class("section-title");
        prog_title.set_xalign(0.0);
        prog_title.set_hexpand(true);
        prog_title.set_wrap(true);
        prog_title.set_wrap_mode(pango::WrapMode::WordChar);
        prog_head.append(&prog_title);
        let prog_time = gtk4::Label::new(Some("0s"));
        prog_time.add_css_class("numeric");
        prog_time.add_css_class("dim-label");
        prog_time.set_valign(gtk4::Align::Center);
        prog_head.append(&prog_time);
        let cancel_btn = action_button("Cancel", "flat", None);
        cancel_btn.set_visible(false);
        prog_head.append(&cancel_btn);
        card_pad.append(&prog_head);

        let prog_overall = gtk4::ProgressBar::new();
        prog_overall.set_hexpand(true);
        prog_overall.add_css_class("prog-bar");
        card_pad.append(&prog_overall);

        let prog_rows_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        card_pad.append(&prog_rows_box);

        let prog_log = gtk4::Label::new(None);
        prog_log.add_css_class("prog-log");
        prog_log.set_wrap(true);
        prog_log.set_wrap_mode(pango::WrapMode::WordChar);
        prog_log.set_selectable(true);
        prog_log.set_xalign(0.0);
        let prog_log_sw = gtk4::ScrolledWindow::new();
        prog_log_sw.set_height_request(150);
        prog_log_sw.set_vexpand(false);
        prog_log_sw.set_focusable(false);
        prog_log_sw.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        prog_log_sw.set_child(Some(&prog_log));
        card_pad.append(&prog_log_sw);
        card.append(&card_pad);
        progress_rev.set_child(Some(&card));
        progress_g.add(&progress_rev);

        // Update settings popover button placed in header controls
        let quiet_cfg = Rc::new(Cell::new(true));

        let auto_row = adw::ActionRow::new();
        auto_row.set_title("Background checks");
        auto_row.set_subtitle_lines(0);
        auto_row.add_prefix(&gtk4::Image::from_icon_name("alarm-symbolic"));
        let auto_switch = gtk4::Switch::new();
        auto_switch.set_valign(gtk4::Align::Center);
        auto_switch.set_tooltip_text(Some("Settings are stored in ~/.config/asusius/config.json"));
        a11y_name(&auto_switch, "Background update checks");
        auto_switch.set_active(cfg.updates.enabled);
        auto_row.add_suffix(&auto_switch);
        auto_row.set_activatable_widget(Some(&auto_switch));

        let skip_row = adw::ActionRow::new();
        skip_row.set_title("Skip packages from unreachable sources");
        skip_row.set_subtitle(
            "Exclude packages from unreachable origins during selection; metadata refresh still queries configured repositories",
        );
        skip_row.set_subtitle_lines(0);
        skip_row.add_prefix(&gtk4::Image::from_icon_name(
            "network-transmit-receive-symbolic",
        ));
        let skip_switch = gtk4::Switch::new();
        skip_switch.set_valign(gtk4::Align::Center);
        skip_switch.set_tooltip_text(Some(
            "Run concurrent pre-flight repository probe and filter unreachable packages from selection",
        ));
        a11y_name(&skip_switch, "Skip packages from unreachable sources");
        skip_switch.set_active(cfg.updates.skip_unreachable);
        skip_row.add_suffix(&skip_switch);
        skip_row.set_activatable_widget(Some(&skip_switch));

        let settings_list = gtk4::ListBox::new();
        settings_list.set_selection_mode(gtk4::SelectionMode::None);
        settings_list.add_css_class("boxed-list");
        settings_list.set_focusable(false);
        settings_list.append(&auto_row);
        settings_list.append(&skip_row);
        let settings_pop_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        settings_pop_box.set_margin_top(10);
        settings_pop_box.set_margin_bottom(10);
        settings_pop_box.set_margin_start(10);
        settings_pop_box.set_margin_end(10);
        settings_pop_box.set_size_request(320, -1);
        settings_pop_box.append(&settings_list);
        let settings_pop = gtk4::Popover::new();
        settings_pop.set_child(Some(&settings_pop_box));
        let settings_btn = gtk4::MenuButton::builder()
            .icon_name("emblem-system-symbolic")
            .popover(&settings_pop)
            .valign(gtk4::Align::Center)
            .build();
        settings_btn.add_css_class("flat");
        settings_btn.set_tooltip_text(Some("Update settings"));
        a11y_name(&settings_btn, "Update settings");
        btns_secondary.append(&settings_btn);

        // Quick filter bar directly above package groups
        let filter_g = adw::PreferencesGroup::new();
        filter_g.set_visible(false);
        let filter_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        filter_bar.add_css_class("linked");
        filter_bar.set_halign(gtk4::Align::Start);
        let all_filter_btn = gtk4::ToggleButton::with_label("All");
        all_filter_btn.set_active(true);
        let sec_filter_btn = gtk4::ToggleButton::with_label("Security");
        sec_filter_btn.set_group(Some(&all_filter_btn));
        filter_bar.append(&all_filter_btn);
        filter_bar.append(&sec_filter_btn);
        filter_g.add(&filter_bar);
        let filter_guard = Rc::new(Cell::new(false));

        let prefs = adw::PreferencesPage::new();
        prefs.add(&hero_g);
        prefs.add(&progress_g);
        prefs.add(&filter_g);
        widen_clamp(&prefs, 1100, 900);
        prefs.set_vexpand(true);

        // Persistent bottom install bar
        let action_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        action_bar.add_css_class("updates-action-bar");
        action_bar.set_visible(false);
        let sel_summary_lbl = gtk4::Label::new(Some("None selected"));
        sel_summary_lbl.add_css_class("numeric");
        sel_summary_lbl.set_xalign(0.0);
        sel_summary_lbl.set_hexpand(true);
        sel_summary_lbl.set_wrap(true);
        sel_summary_lbl.set_wrap_mode(pango::WrapMode::WordChar);
        let all_btn = action_button("Install updates", "suggested-action", None);
        all_btn.set_valign(gtk4::Align::Center);
        action_bar.append(&sel_summary_lbl);
        action_bar.append(&all_btn);

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&banner);
        root.append(&prefs);
        root.append(&action_bar);

        let ui = Rc::new(RefCell::new(UiRefs {
            ctx,
            prefs: prefs.clone(),
            banner,
            hero_box,
            hero_icon,
            hero_title,
            hero_sub,
            btns_box,
            spinner,
            check_btn: check_btn.clone(),
            filter_g,
            all_filter_btn: all_filter_btn.clone(),
            sec_filter_btn: sec_filter_btn.clone(),
            filter_guard: Rc::clone(&filter_guard),
            action_bar,
            sel_summary_lbl,
            all_btn: all_btn.clone(),
            auto_row,
            auto_switch: auto_switch.clone(),
            skip_switch: skip_switch.clone(),
            quiet_cfg: Rc::clone(&quiet_cfg),
            progress_g,
            progress_rev,
            prog_spinner,
            prog_title,
            prog_time,
            cancel_btn: cancel_btn.clone(),
            prog_overall,
            prog_rows_box,
            prog_log,
            prog_log_sw,
            dynamic_groups: Vec::new(),
            history_group: None,
            apt_probe_pill: None,
            prog_timer: None,
            state,
        }));

        // Wire signals using Weak<RefCell<UiRefs>>
        let ui_rst = Rc::downgrade(&ui);
        ui.borrow().banner.connect_button_clicked(move |_| {
            if let Some(u) = ui_rst.upgrade() {
                prompt_restart(&u);
            }
        });

        let ui_chk = Rc::downgrade(&ui);
        check_btn.connect_clicked(move |_| {
            if let Some(u) = ui_chk.upgrade() {
                trigger_check(&u, true);
            }
        });

        let updates_actions = gio::SimpleActionGroup::new();
        let force_act = gio::SimpleAction::new("force-refresh", None);
        let ui_ref = Rc::downgrade(&ui);
        force_act.connect_activate(move |_, _| {
            if let Some(u) = ui_ref.upgrade() {
                trigger_check(&u, true);
            }
        });
        updates_actions.add_action(&force_act);

        let open_sw_act = gio::SimpleAction::new("open-software", None);
        open_sw_act.set_enabled(software_available());
        let ui_sw = Rc::downgrade(&ui);
        open_sw_act.connect_activate(move |_, _| {
            if let Some(u) = ui_sw.upgrade() {
                let toast_fn = Rc::clone(&u.borrow().ctx.toast);
                match launch_gnome_software() {
                    Ok(msg) => toast_fn(&msg),
                    Err(err) => toast_fn(&err),
                }
            }
        });
        updates_actions.add_action(&open_sw_act);

        let export_act = gio::SimpleAction::new("export-updates", None);
        let ui_man = Rc::downgrade(&ui);
        export_act.connect_activate(move |_, _| {
            let Some(u) = ui_man.upgrade() else { return };
            let (rep_opt, win, toast_fn) = {
                let u_ref = u.borrow();
                let rep = u_ref.state.borrow().report.clone();
                (rep, u_ref.ctx.window.clone(), Rc::clone(&u_ref.ctx.toast))
            };
            let Some(rep) = rep_opt else {
                toast_fn("Check for updates first to export available updates");
                return;
            };
            let payload = format_update_manifest_json(&rep);
            let ts = now_unix() as u64;
            let fd = gtk4::FileDialog::builder()
                .title("Export Available Updates")
                .initial_name(format!("asusius-updates-{ts}.json"))
                .build();
            let p_c = payload.clone();
            let t_c = Rc::clone(&toast_fn);
            fd.save(Some(&win), gio::Cancellable::NONE, move |res| match res {
                Ok(file) => {
                    if let Some(path) = file.path() {
                        match std::fs::write(&path, &p_c) {
                            Ok(()) => t_c(&format!("Updates list saved to {}", path.display())),
                            Err(e) => t_c(&format!("Could not save updates list: {e}")),
                        }
                    }
                }
                Err(err) => {
                    if err.matches(gtk4::DialogError::Dismissed) {
                        return;
                    }
                    let dir = asusius_core::config::state_dir().join("manifests");
                    let _ = std::fs::create_dir_all(&dir);
                    let fallback = dir.join(format!("available-updates-{ts}.json"));
                    if std::fs::write(&fallback, &p_c).is_ok() {
                        t_c(&format!("Saved updates list to {}", fallback.display()));
                    }
                }
            });
        });
        updates_actions.add_action(&export_act);
        root.insert_action_group("updates", Some(&updates_actions));

        let ui_all = Rc::downgrade(&ui);
        all_btn.connect_clicked(move |_| {
            if let Some(u) = ui_all.upgrade() {
                update_all_selected(&u);
            }
        });

        let ui_can = Rc::downgrade(&ui);
        cancel_btn.connect_clicked(move |_| {
            if let Some(u) = ui_can.upgrade() {
                let u_ref = u.borrow();
                u_ref.cancel_btn.set_label("Cancelling…");
                u_ref.cancel_btn.set_sensitive(false);
                u_ref.ctx.hub.send(GuiCommand::CancelUpdates);
            }
        });

        let ui_auto = Rc::downgrade(&ui);
        auto_switch.connect_active_notify(move |sw| {
            let Some(u) = ui_auto.upgrade() else { return };
            let enabled = sw.is_active();
            let (quiet, hub, prev_enabled) = {
                let u_ref = u.borrow();
                if u_ref.quiet_cfg.get() {
                    return;
                }
                let mut st = u_ref.state.borrow_mut();
                let prev = st.config.updates.enabled;
                st.config.updates.enabled = enabled;
                (Rc::clone(&u_ref.quiet_cfg), Rc::clone(&u_ref.ctx.hub), prev)
            };
            let _ = quiet;
            sync_auto_row_ui(&u);
            hub.send(GuiCommand::PatchAppConfig {
                patch: ConfigPatch::SetUpdatesEnabled {
                    expected: Some(prev_enabled),
                    value: enabled,
                },
                reload_daemon: true,
            });
        });

        let ui_skip = Rc::downgrade(&ui);
        skip_switch.connect_active_notify(move |sw| {
            let Some(u) = ui_skip.upgrade() else { return };
            let skip = sw.is_active();
            let (hub, prev_skip) = {
                let u_ref = u.borrow();
                if u_ref.quiet_cfg.get() {
                    return;
                }
                let mut st = u_ref.state.borrow_mut();
                let prev = st.config.updates.skip_unreachable;
                st.config.updates.skip_unreachable = skip;
                st.selection.skip_unreachable_repos = skip;
                (Rc::clone(&u_ref.ctx.hub), prev)
            };
            sync_selection_controls(&u);
            render_page(&u);
            hub.send(GuiCommand::PatchAppConfig {
                patch: ConfigPatch::SetUpdatesSkipUnreachable {
                    expected: Some(prev_skip),
                    value: skip,
                },
                reload_daemon: true,
            });
        });

        let ui_all_filt = Rc::downgrade(&ui);
        all_filter_btn.connect_toggled(move |btn| {
            let Some(u) = ui_all_filt.upgrade() else {
                return;
            };
            if u.borrow().filter_guard.get() || !btn.is_active() {
                return;
            }
            u.borrow().state.borrow_mut().security_only = false;
            render_page(&u);
            sync_selection_controls(&u);
        });
        let ui_sec_filt = Rc::downgrade(&ui);
        sec_filter_btn.connect_toggled(move |btn| {
            let Some(u) = ui_sec_filt.upgrade() else {
                return;
            };
            if u.borrow().filter_guard.get() || !btn.is_active() {
                return;
            }
            u.borrow().state.borrow_mut().security_only = true;
            render_page(&u);
            sync_selection_controls(&u);
        });

        quiet_cfg.set(false);
        sync_auto_row_ui(&ui);

        Self { root, ui }
    }
}

impl Drop for UpdatesPage {
    fn drop(&mut self) {
        stop_prog_timer(&self.ui);
    }
}

impl PageWidget for UpdatesPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn can_park(&self) -> bool {
        !self.ui.borrow().state.borrow().prog_running
    }

    fn on_shown(&mut self) {
        // Reload config and cached updates.json on show; auto-check if stale > 6h.
        let fresh_cfg = AppConfig::load(Some(&config_path())).unwrap_or_default();
        let (need_cache_load, should_check) = {
            let u_ref = self.ui.borrow();
            u_ref.quiet_cfg.set(true);
            u_ref.auto_switch.set_active(fresh_cfg.updates.enabled);
            u_ref
                .skip_switch
                .set_active(fresh_cfg.updates.skip_unreachable);
            u_ref.quiet_cfg.set(false);

            let mut st = u_ref.state.borrow_mut();
            st.shown = true;
            st.config = fresh_cfg.clone();
            st.selection.skip_unreachable_repos = fresh_cfg.updates.skip_unreachable;
            if st.report.is_none() {
                if let Some(cached) = read_updates_cache() {
                    st.report = Some(cached);
                }
            }
            let stale = st
                .report
                .as_ref()
                .is_none_or(|r| now_unix() - r.checked_ts > STALE_H * 3600.0);
            let check = !st.checked_initial && stale && !st.busy;
            st.checked_initial = true;
            (st.report.is_some(), check)
        };
        sync_auto_row_ui(&self.ui);
        if need_cache_load {
            let cnt = self
                .ui
                .borrow()
                .state
                .borrow()
                .report
                .as_ref()
                .map(|r| r.update_count())
                .unwrap_or(0);
            (self.ui.borrow().ctx.set_updates_badge)(cnt);
        }
        render_page(&self.ui);
        self.ui
            .borrow()
            .ctx
            .hub
            .send(GuiCommand::FetchUpdateHistory);
        if should_check && self.ui.borrow().ctx.hub.claim_initial_updates_check() {
            trigger_check(&self.ui, true);
        }
        let running = self.ui.borrow().state.borrow().prog_running;
        if running {
            start_prog_timer(&self.ui);
        }
    }

    fn on_hidden(&mut self) {
        stop_prog_timer(&self.ui);
        let (prefs, old_groups, old_hist) = {
            let mut u = self.ui.borrow_mut();
            let old_groups = std::mem::take(&mut u.dynamic_groups);
            let old_hist = u.history_group.take();
            u.apt_probe_pill = None;
            let mut st = u.state.borrow_mut();
            st.shown = false;
            if !st.prog_running {
                st.report = None;
            }
            st.history.clear();
            st.history.shrink_to_fit();
            st.history_loaded = false;
            (u.prefs.clone(), old_groups, old_hist)
        };
        for w in old_groups {
            prefs.remove(&w);
        }
        if let Some(hg) = old_hist {
            prefs.remove(&hg);
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        let changed = {
            let u_ref = self.ui.borrow();
            u_ref.hero_box.set_orientation(if level >= 2 {
                gtk4::Orientation::Vertical
            } else {
                gtk4::Orientation::Horizontal
            });
            u_ref.btns_box.set_orientation(if level >= 3 {
                gtk4::Orientation::Vertical
            } else {
                gtk4::Orientation::Horizontal
            });
            u_ref.btns_box.set_halign(if level >= 2 {
                gtk4::Align::Start
            } else {
                gtk4::Align::End
            });
            u_ref.hero_icon.set_visible(level < 3);
            let mut st = u_ref.state.borrow_mut();
            let old = st.breakpoint_level;
            st.breakpoint_level = level;
            old != level
        };
        if changed {
            render_page(&self.ui);
        }
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, _temp_unit: &str) {
        self.ui.borrow().state.borrow_mut().last_telemetry = Some(snap.clone());
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::UpdatesChecked(res) => {
                set_busy(&self.ui, false, None);
                match res {
                    Ok(rep) => {
                        let count = rep.update_count();
                        let shown = {
                            let u_ref = self.ui.borrow();
                            let mut st = u_ref.state.borrow_mut();
                            st.report = Some(rep.clone());
                            if st.shown {
                                st.checked_initial = true;
                            }
                            (u_ref.ctx.set_updates_badge)(count);
                            st.shown
                        };
                        if shown {
                            render_page(&self.ui);
                        }
                    }
                    Err(e) => {
                        let u_ref = self.ui.borrow();
                        u_ref.hero_sub.set_label(&format!("Check failed: {e}"));
                        (u_ref.ctx.toast)(e);
                        drop(u_ref);
                        render_page(&self.ui);
                    }
                }
            }
            GuiEvent::PreflightDone(probes) => {
                // Update only the preflight report data & apt probe pill — NEVER clobber checkboxes!
                let bad_n = probes.iter().filter(|p| !p.reachable).count();
                let total_n = probes.len();
                let u_ref = self.ui.borrow();
                if let Some(ref mut rep) = u_ref.state.borrow_mut().report {
                    rep.preflight = probes.clone();
                }
                if let Some(ref pill) = u_ref.apt_probe_pill {
                    if total_n > 0 {
                        if bad_n > 0 {
                            set_pill_tone(pill, &format_unreachable_repos_label(bad_n), "warn");
                        } else {
                            let ok_lbl = if total_n == 1 {
                                "1 repo OK".to_string()
                            } else {
                                format!("{total_n} repos OK")
                            };
                            set_pill_tone(pill, &ok_lbl, "ok");
                        }
                    }
                }
                drop(u_ref);
                sync_selection_controls(&self.ui);
            }
            GuiEvent::ChangelogLoaded(res) => match res {
                Ok(entry) => {
                    let parent = self.ui.borrow().ctx.window.clone();
                    show_changelog_dialog(&parent, entry);
                }
                Err(e) => (self.ui.borrow().ctx.toast)(e),
            },
            GuiEvent::UpdateProgress(p) => {
                handle_progress_event(&self.ui, p);
            }
            GuiEvent::UpdatesApplied {
                diffs,
                ok,
                summary,
                error_detail,
                failed_repos,
            } => {
                end_progress_panel(&self.ui);
                set_busy(&self.ui, false, None);
                {
                    let u_ref = self.ui.borrow();
                    let mut st = u_ref.state.borrow_mut();
                    st.last_diffs = diffs.clone();
                    if *ok {
                        st.last_apply_error = None;
                        st.last_failed_repos.clear();
                    } else {
                        st.last_apply_error =
                            error_detail.clone().or_else(|| Some(summary.clone()));
                        st.last_failed_repos = failed_repos.clone();
                    }
                    st.selection.install_with_deps_ids.clear();
                    (u_ref.ctx.toast)(summary);
                }
                render_page(&self.ui);
                let hub = Rc::clone(&self.ui.borrow().ctx.hub);
                hub.send(GuiCommand::FetchUpdateHistory);
            }
            GuiEvent::UpdateHistoryLoaded(recs) => {
                let shown = {
                    let u_ref = self.ui.borrow();
                    let mut st = u_ref.state.borrow_mut();
                    st.history = recs.clone();
                    st.history_loaded = true;
                    st.shown
                };
                if shown {
                    refresh_history_group(&self.ui);
                }
            }
            _ => {}
        }
    }
}

fn sync_auto_row_ui(ui: &Rc<RefCell<UiRefs>>) {
    let u = ui.borrow();
    let cfg = &u.state.borrow().config.updates;
    if !cfg.enabled {
        u.auto_row
            .set_subtitle("Off. Turn on automatic checks with the switch.");
    } else {
        let iv = cfg.interval_h;
        let mut text = format!(
            "asusiusd checks at most every {} hour{}",
            iv,
            if (iv - 1.0).abs() < 1e-6 { "" } else { "s" }
        );
        if cfg.respect_metered {
            text.push_str(", not on metered connections");
        }
        if cfg.notify {
            text.push_str(", and notifies once per new update");
        }
        u.auto_row.set_subtitle(&esc(&text));
    }
}

fn set_busy(ui: &Rc<RefCell<UiRefs>>, busy: bool, msg: Option<&str>) {
    let u = ui.borrow();
    u.state.borrow_mut().busy = busy;
    u.spinner.set_visible(busy);
    u.spinner.set_spinning(busy);
    u.check_btn.set_sensitive(!busy);
    let can_all = {
        let st = u.state.borrow();
        st.report.as_ref().is_some_and(|r| {
            !asusius_sys::updates_runner::filter_selected_items(r, &st.selection).is_empty()
        })
    };
    u.all_btn.set_sensitive(!busy && can_all);
    for g in &u.dynamic_groups {
        g.set_sensitive(!busy);
    }
    if let Some(ref hg) = u.history_group {
        hg.set_sensitive(!busy);
    }
    if busy {
        if u.state.borrow().report.is_none() {
            u.hero_title.set_label("Checking for updates…");
            u.hero_sub
                .set_label(msg.unwrap_or("Querying package and firmware sources"));
        } else if let Some(txt) = msg {
            u.hero_sub.set_label(txt);
        }
    }
}

fn sync_selection_controls(ui: &Rc<RefCell<UiRefs>>) {
    let u = ui.borrow();
    let st = u.state.borrow();
    if let Some(ref rep) = st.report {
        let mut eff_sel = st.selection.clone();
        if st.security_only {
            for item in rep.items() {
                if !item.security {
                    eff_sel.excluded_ids.insert(item.id.clone());
                }
            }
        }
        let sel_items = asusius_sys::updates_runner::filter_selected_items(rep, &eff_sel);
        let n = sel_items.len();
        let sum_bytes: u64 = sel_items.iter().filter_map(|i| i.size).sum();
        u.all_btn.set_sensitive(!st.busy && n > 0);
        if n > 0 {
            u.all_btn.set_label(&format!(
                "Install {n} update{}",
                if n == 1 { "" } else { "s" }
            ));
            if sum_bytes > 0 {
                u.sel_summary_lbl
                    .set_label(&format!("{n} selected · {}", human_size(sum_bytes)));
            } else {
                u.sel_summary_lbl.set_label(&format!("{n} selected"));
            }
        } else {
            u.all_btn.set_label("Install updates");
            u.sel_summary_lbl.set_label("None selected");
        }
    }
}

fn trigger_check(ui: &Rc<RefCell<UiRefs>>, refresh_metadata: bool) {
    let (busy, skip, hub) = {
        let u = ui.borrow();
        let st = u.state.borrow();
        (
            st.busy,
            st.config.updates.skip_unreachable,
            Rc::clone(&u.ctx.hub),
        )
    };
    if busy {
        return;
    }
    ui.borrow().state.borrow_mut().last_diffs.clear();
    let msg = if refresh_metadata {
        "Refreshing package lists and firmware metadata…"
    } else {
        "Checking every source…"
    };
    set_busy(ui, true, Some(msg));
    if refresh_metadata {
        hub.send(GuiCommand::RefreshUpdates {
            refresh_metadata: true,
            skip_unreachable: skip,
        });
    } else {
        hub.send(GuiCommand::CheckUpdates);
    }
}

fn stop_prog_timer(ui: &Rc<RefCell<UiRefs>>) {
    let mut u = ui.borrow_mut();
    if let Some(id) = u.prog_timer.take() {
        id.remove();
    }
}

fn start_prog_timer(ui: &Rc<RefCell<UiRefs>>) {
    stop_prog_timer(ui);
    let ui_w = Rc::downgrade(ui);
    let id = glib::timeout_add_local(std::time::Duration::from_millis(TICK_MS), move || {
        let Some(u) = ui_w.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let u_ref = u.borrow();
        let st = u_ref.state.borrow();
        if !st.prog_running {
            drop(st);
            drop(u_ref);
            u.borrow_mut().prog_timer = None;
            return glib::ControlFlow::Break;
        }
        if let Some(t0) = st.prog_started {
            u_ref
                .prog_time
                .set_label(&fmt_duration(t0.elapsed().as_secs_f64()));
        }
        glib::ControlFlow::Continue
    });
    ui.borrow_mut().prog_timer = Some(id);
}

fn start_progress_panel(ui: &Rc<RefCell<UiRefs>>, sources: &[String]) {
    {
        let u_ref = ui.borrow();
        while let Some(ch) = u_ref.prog_rows_box.first_child() {
            u_ref.prog_rows_box.remove(&ch);
        }
        let mut st = u_ref.state.borrow_mut();
        st.prog_running = true;
        st.prog_started = Some(Instant::now());
        st.prog_lines.clear();
        st.prog_sources.clear();

        for src in sources {
            let row_bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
            let ico = gtk4::Image::from_icon_name(source_icon(src));
            ico.set_valign(gtk4::Align::Start);
            ico.set_margin_top(2);
            row_bx.append(&ico);

            let mid = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            mid.set_hexpand(true);
            let title_lbl = gtk4::Label::new(Some(source_title(src)));
            title_lbl.add_css_class("body");
            title_lbl.set_xalign(0.0);
            title_lbl.set_wrap(true);
            let phase_lbl = gtk4::Label::new(Some("Waiting…"));
            phase_lbl.add_css_class("dim-label");
            phase_lbl.set_xalign(0.0);
            phase_lbl.set_wrap(true);
            phase_lbl.set_wrap_mode(pango::WrapMode::WordChar);
            let bar = gtk4::ProgressBar::new();
            bar.set_hexpand(true);
            bar.add_css_class("prog-bar");
            mid.append(&title_lbl);
            mid.append(&phase_lbl);
            mid.append(&bar);
            row_bx.append(&mid);
            u_ref.prog_rows_box.append(&row_bx);
            st.prog_sources.insert(
                src.clone(),
                ProgSourceRow {
                    phase: phase_lbl,
                    bar,
                },
            );
        }

        u_ref.prog_title.set_label("Installing updates");
        u_ref.prog_spinner.start();
        u_ref.prog_time.set_label("0s");
        u_ref.prog_overall.set_fraction(0.02);
        u_ref.prog_log.set_label("");
        u_ref.cancel_btn.set_visible(true);
        u_ref.cancel_btn.set_label("Cancel");
        u_ref.cancel_btn.set_sensitive(true);
        u_ref.progress_g.set_visible(true);
        u_ref.progress_rev.set_reveal_child(true);
    }
    start_prog_timer(ui);
}

fn handle_progress_event(ui: &Rc<RefCell<UiRefs>>, p: &UpdateProgress) {
    let u_ref = ui.borrow();
    let mut st = u_ref.state.borrow_mut();
    if !st.prog_running {
        st.prog_running = true;
        st.prog_started = Some(Instant::now());
        u_ref.progress_g.set_visible(true);
        u_ref.progress_rev.set_reveal_child(true);
        u_ref.prog_spinner.start();
        u_ref.cancel_btn.set_visible(true);
        u_ref.cancel_btn.set_sensitive(true);
    }
    u_ref.prog_overall.set_fraction(p.fraction.clamp(0.0, 1.0));
    if !p.stage.is_empty() {
        u_ref.prog_title.set_label(&p.stage);
    }
    if let Some(row) = st.prog_sources.get(&p.source) {
        let msg = if p.line.is_empty() {
            p.stage.clone()
        } else {
            format!("{} · {}", p.stage, p.line)
        };
        row.phase.set_label(&msg);
        row.bar.set_fraction(p.fraction.clamp(0.0, 1.0));
    }
    if !p.line.trim().is_empty() {
        st.prog_lines.push(p.line.clone());
        if st.prog_lines.len() > 60 {
            let drop_n = st.prog_lines.len() - 60;
            st.prog_lines.drain(..drop_n);
        }
        u_ref.prog_log.set_label(&st.prog_lines.join("\n"));
        let vadj = u_ref.prog_log_sw.vadjustment();
        vadj.set_value(vadj.upper());
    }
}

fn end_progress_panel(ui: &Rc<RefCell<UiRefs>>) {
    stop_prog_timer(ui);
    let u_ref = ui.borrow();
    u_ref.state.borrow_mut().prog_running = false;
    u_ref.prog_spinner.stop();
    u_ref.progress_rev.set_reveal_child(false);
    u_ref.progress_g.set_visible(false);
    u_ref.cancel_btn.set_visible(false);
}

fn battery_block(tele: Option<&TelemetrySnapshot>) -> Option<String> {
    let Some(t) = tele else {
        return Some("Waiting for power information".into());
    };
    let on_ac = match t.battery.on_ac {
        Some(ac) => ac,
        None => {
            let st = t
                .battery
                .status
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match st.as_str() {
                "charging" | "full" => true,
                "discharging" => false,
                _ => return Some("Waiting for power information".into()),
            }
        }
    };
    if !on_ac {
        return Some("Connect the charger first: firmware is only installed on AC power.".into());
    }
    if t.battery.present {
        match t.battery.percent {
            Some(pct) if pct < FIRMWARE_MIN_BATTERY => {
                return Some(format!(
                    "The battery is at {pct}%. Let it charge above {FIRMWARE_MIN_BATTERY}% before updating firmware."
                ));
            }
            None => return Some("Waiting for power information".into()),
            Some(_) => {}
        }
    }
    None
}

fn update_all_selected(ui: &Rc<RefCell<UiRefs>>) {
    let (rep_opt, items) = {
        let u = ui.borrow();
        let st = u.state.borrow();
        if st.busy {
            return;
        }
        let Some(ref rep) = st.report else {
            return;
        };
        let mut eff_sel = st.selection.clone();
        if st.security_only {
            for item in rep.items() {
                if !item.security {
                    eff_sel.excluded_ids.insert(item.id.clone());
                }
            }
        }
        let list: Vec<UpdateItem> =
            asusius_sys::updates_runner::filter_selected_items(rep, &eff_sel)
                .into_iter()
                .cloned()
                .collect();
        (Some(rep.clone()), list)
    };
    if let Some(rep) = rep_opt {
        confirm_and_apply(ui, &rep, items, false);
    }
}

fn update_source_selected(ui: &Rc<RefCell<UiRefs>>, source: &str) {
    let (rep_opt, items, toast_fn) = {
        let u = ui.borrow();
        let st = u.state.borrow();
        if st.busy {
            return;
        }
        let Some(ref rep) = st.report else {
            return;
        };
        let mut eff_sel = st.selection.clone();
        if st.security_only {
            for item in rep.items() {
                if !item.security {
                    eff_sel.excluded_ids.insert(item.id.clone());
                }
            }
        }
        let list: Vec<UpdateItem> =
            asusius_sys::updates_runner::filter_selected_items(rep, &eff_sel)
                .into_iter()
                .filter(|i| i.source == source)
                .cloned()
                .collect();
        (Some(rep.clone()), list, Rc::clone(&u.ctx.toast))
    };
    if items.is_empty() {
        toast_fn(&format!("No updates selected in {}", source_title(source)));
        return;
    }
    if let Some(rep) = rep_opt {
        confirm_and_apply(ui, &rep, items, false);
    }
}

fn update_single_item(ui: &Rc<RefCell<UiRefs>>, item: UpdateItem, with_deps: bool) {
    let rep_opt = {
        let u = ui.borrow();
        let st = u.state.borrow();
        if st.busy {
            return;
        }
        st.report.clone()
    };
    if let Some(rep) = rep_opt {
        confirm_and_apply(ui, &rep, vec![item], with_deps);
    }
}

fn confirm_and_apply(
    ui: &Rc<RefCell<UiRefs>>,
    rep: &UpdatesReport,
    mut items: Vec<UpdateItem>,
    with_deps: bool,
) {
    if items.is_empty() {
        return;
    }
    let (parent, tele, base_sel) = {
        let u = ui.borrow();
        let st = u.state.borrow();
        (
            u.ctx.window.clone(),
            st.last_telemetry.clone(),
            st.selection.clone(),
        )
    };

    let mut skipped_note = String::new();
    let invalid_fw_ids: std::collections::BTreeSet<String> = items
        .iter()
        .filter(|i| {
            i.source == "fwupd"
                && asusius_sys::updates_runner::validate_fwupd_launch_target(i, rep).is_err()
        })
        .map(|i| i.id.clone())
        .collect();
    if !invalid_fw_ids.is_empty() {
        items.retain(|i| !invalid_fw_ids.contains(&i.id));
        if items.is_empty() {
            let dlg = adw::AlertDialog::new(
                Some("Firmware update not started"),
                Some("Refresh to identify this device."),
            );
            dlg.add_response("ok", "OK");
            dlg.present(Some(&parent));
            return;
        }
        skipped_note = "\n\nUnidentified firmware skipped. Refresh to identify this device.".into();
    }

    let has_fw = items.iter().any(|i| {
        i.apply_method == "fwupd"
            || i.extra.get("require_ac").and_then(|v| v.as_bool()) == Some(true)
    });
    if has_fw {
        if let Some(block) = battery_block(tele.as_ref()) {
            items.retain(|i| i.apply_method != "fwupd");
            if items.is_empty() {
                let dlg = adw::AlertDialog::new(Some("Firmware update not started"), Some(&block));
                dlg.add_response("ok", "OK");
                dlg.present(Some(&parent));
                return;
            }
            skipped_note.push_str(&format!("\n\nFirmware is skipped. {block}"));
        }
    }

    let still_fw = items.iter().any(|i| i.apply_method == "fwupd");
    let mut lines: Vec<String> = items
        .iter()
        .take(10)
        .map(|i| {
            format!(
                "• {} ({} › {})",
                i.name,
                i.current.as_deref().unwrap_or("?"),
                i.available.as_deref().unwrap_or("?")
            )
        })
        .collect();
    if items.len() > 10 {
        lines.push(format!("… and {} more", items.len() - 10));
    }
    let mut body = lines.join("\n");
    if with_deps {
        body.push_str("\n\nPackageKit will install required new dependencies together.");
    }
    body.push_str(&skipped_note);
    if still_fw {
        body.push_str("\n\n");
        body.push_str(FIRMWARE_WARNING);
    }
    body.push_str(
        "\n\nEach system service asks for your password if it needs one. This can take a while; you can keep using the laptop.",
    );

    let n = items.len();
    let heading = format!("Install {n} update{}?", if n == 1 { "" } else { "s" });
    let confirm_lbl = if still_fw {
        "Update firmware"
    } else if with_deps {
        "Install"
    } else {
        "Update"
    };

    let ui_w = Rc::downgrade(ui);
    let rep_c = rep.clone();
    confirm_dialog(&parent, &heading, &body, confirm_lbl, still_fw, move || {
        let Some(u) = ui_w.upgrade() else { return };
        {
            let u_ref = u.borrow();
            let mut st = u_ref.state.borrow_mut();
            st.last_apply_error = None;
            st.last_failed_repos.clear();
        }
        let wanted_ids: BTreeSet<String> = items.iter().map(|i| i.id.clone()).collect();
        let mut sel = base_sel.clone();
        for it in rep_c.items() {
            if !wanted_ids.contains(&it.id) {
                sel.excluded_ids.insert(it.id.clone());
            } else {
                sel.excluded_ids.remove(&it.id);
            }
        }
        if with_deps {
            for id in &wanted_ids {
                sel.install_with_deps_ids.insert(id.clone());
            }
        }
        let sources: Vec<String> = items
            .iter()
            .map(|i| i.source.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        set_busy(&u, true, Some("Installing updates…"));
        start_progress_panel(&u, &sources);
        u.borrow().ctx.hub.send(GuiCommand::ApplyUpdates {
            report: rep_c.clone(),
            selection: sel,
        });
    });
}

fn prompt_restart(ui: &Rc<RefCell<UiRefs>>) {
    let (parent, hub) = {
        let u = ui.borrow();
        (u.ctx.window.clone(), Rc::clone(&u.ctx.hub))
    };
    confirm_dialog(
        &parent,
        "Restart now?",
        "GNOME asks to close your apps first; save your work. Pending kernel, driver and firmware updates finish during the restart.",
        "Restart…",
        true,
        move || {
            hub.send(GuiCommand::RebootSystem);
        },
    );
}

fn show_changelog_dialog(
    parent: &adw::ApplicationWindow,
    entry: &asusius_core::models::ChangelogEntry,
) {
    let advs: Vec<SecurityAdvisory> = if entry.advisories.is_empty() {
        extract_security_advisories(&entry.summary)
    } else {
        entry.advisories.clone()
    };

    let dlg = adw::Dialog::builder()
        .title(format!("{} — Changelog & CVEs", entry.package))
        .content_width(580)
        .content_height(460)
        .build();

    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    tv.add_top_bar(&hb);

    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    vbox.set_margin_top(12);
    vbox.set_margin_bottom(14);
    vbox.set_margin_start(14);
    vbox.set_margin_end(14);

    if entry.from_version.is_some() || entry.to_version.is_some() {
        let ver_lbl = gtk4::Label::new(Some(&format!(
            "{}: {} › {}",
            entry.package,
            entry.from_version.as_deref().unwrap_or("?"),
            entry.to_version.as_deref().unwrap_or("?")
        )));
        ver_lbl.add_css_class("heading");
        ver_lbl.set_xalign(0.0);
        vbox.append(&ver_lbl);
    }

    if !advs.is_empty() {
        let flow = gtk4::FlowBox::new();
        flow.set_selection_mode(gtk4::SelectionMode::None);
        flow.set_column_spacing(6);
        flow.set_row_spacing(6);
        for a in advs.iter().take(12) {
            let link = gtk4::LinkButton::with_label(&a.url, &a.id);
            link.add_css_class("pill");
            link.add_css_class("err");
            flow.insert(&link, -1);
            if let Some(child) = link.parent() {
                child.set_focusable(false);
            }
        }
        vbox.append(&flow);
    }

    let txt = gtk4::TextView::new();
    txt.set_editable(false);
    txt.set_monospace(true);
    txt.set_wrap_mode(gtk4::WrapMode::WordChar);
    txt.buffer().set_text(if entry.summary.trim().is_empty() {
        "No changelog entries returned."
    } else {
        entry.summary.trim()
    });
    let sc = gtk4::ScrolledWindow::new();
    sc.set_vexpand(true);
    sc.set_focusable(false);
    sc.set_child(Some(&txt));
    vbox.append(&sc);

    tv.set_content(Some(&vbox));
    dlg.set_child(Some(&tv));
    dlg.present(Some(parent));
}

fn render_page(ui: &Rc<RefCell<UiRefs>>) {
    let (
        prefs,
        old_groups,
        old_hist,
        rep_opt,
        mut sel_snap,
        security_only,
        last_diffs,
        last_apply_error,
        last_failed_repos,
        bp_level,
        busy,
    ) = {
        let mut u = ui.borrow_mut();
        let prefs = u.prefs.clone();
        let old_groups = std::mem::take(&mut u.dynamic_groups);
        let old_hist = u.history_group.take();
        u.apt_probe_pill = None;
        let mut st = u.state.borrow_mut();
        if st.report.as_ref().is_some_and(|r| r.security_count() == 0) {
            st.security_only = false;
        }
        (
            prefs,
            old_groups,
            old_hist,
            st.report.clone(),
            st.selection.clone(),
            st.security_only,
            st.last_diffs.clone(),
            st.last_apply_error.clone(),
            st.last_failed_repos.clone(),
            st.breakpoint_level,
            st.busy,
        )
    };
    for w in old_groups {
        prefs.remove(&w);
    }
    if let Some(hg) = old_hist {
        prefs.remove(&hg);
    }
    if security_only {
        if let Some(ref rep) = rep_opt {
            for item in rep.items() {
                if !item.security {
                    sel_snap.excluded_ids.insert(item.id.clone());
                }
            }
        }
    }

    let now = now_unix();
    let u = ui.borrow();

    if let Some(ref rep) = rep_opt {
        let total = rep.update_count();
        let sec = rep.security_count();
        let failed_checks = rep.sources.iter().filter(|s| !s.error.is_empty()).count();
        if total > 0 {
            u.hero_title.set_label(&format!(
                "{total} update{} available",
                if total == 1 { "" } else { "s" }
            ));
            u.hero_icon
                .set_icon_name(Some("software-update-available-symbolic"));
            u.hero_icon.remove_css_class("ok");
        } else if failed_checks > 0 {
            u.hero_title.set_label("Update check incomplete");
            u.hero_icon.set_icon_name(Some("dialog-warning-symbolic"));
            u.hero_icon.remove_css_class("ok");
        } else {
            u.hero_title.set_label("Everything is up to date");
            u.hero_icon.set_icon_name(Some("emblem-ok-symbolic"));
            u.hero_icon.add_css_class("ok");
        }

        let mut sub_parts = Vec::new();
        if sec > 0 {
            sub_parts.push(format!(
                "{sec} security update{}",
                if sec == 1 { "" } else { "s" }
            ));
        }
        sub_parts.push(format!("Checked {}", age_text(rep.checked_ts, now)));
        if failed_checks > 0 {
            let noun = if failed_checks == 1 {
                "source check needs"
            } else {
                "source checks need"
            };
            sub_parts.push(format!(
                "{failed_checks} {noun} attention; try Check Updates again"
            ));
        }
        let mut per_src_counts = Vec::new();
        for src in &rep.sources {
            let cnt = src.items.iter().filter(|i| item_counts(i)).count();
            if cnt > 0 {
                per_src_counts.push(format!(
                    "{} {cnt}",
                    source_title(&src.source).to_ascii_lowercase()
                ));
            }
        }
        if !per_src_counts.is_empty() {
            sub_parts.push(per_src_counts.join(", "));
        }
        let held = rep
            .items()
            .into_iter()
            .filter(|i| item_is_waiting(i))
            .count();
        if held > 0 {
            sub_parts.push(format!("{held} held back"));
        }
        if !busy {
            u.hero_sub.set_label(&sub_parts.join(" · "));
        }

        if total > 0 {
            u.filter_guard.set(true);
            u.all_filter_btn.set_label(&format!("All {total}"));
            u.sec_filter_btn.set_label(&format!("Security {sec}"));
            u.sec_filter_btn.set_sensitive(sec > 0);
            u.all_filter_btn.set_active(!security_only);
            u.sec_filter_btn.set_active(security_only);
            u.filter_guard.set(false);
            u.filter_g.set_visible(true);
        } else {
            u.filter_g.set_visible(false);
        }

        let any_selectable = rep.items().into_iter().any(item_selectable);
        u.action_bar.set_visible(any_selectable);
        let sel_items = asusius_sys::updates_runner::filter_selected_items(rep, &sel_snap);
        let selected_n = sel_items.len();
        let sum_bytes: u64 = sel_items.iter().filter_map(|i| i.size).sum();
        u.all_btn.set_sensitive(!busy && selected_n > 0);
        if selected_n > 0 {
            u.all_btn.set_label(&format!(
                "Install {selected_n} update{}",
                if selected_n == 1 { "" } else { "s" }
            ));
            if sum_bytes > 0 {
                u.sel_summary_lbl.set_label(&format!(
                    "{selected_n} selected · {}",
                    human_size(sum_bytes)
                ));
            } else {
                u.sel_summary_lbl
                    .set_label(&format!("{selected_n} selected"));
            }
        } else {
            u.all_btn.set_label("Install updates");
            u.sel_summary_lbl.set_label("None selected");
        }

        let pending_restart = rep.reboot_required
            || rep.items().into_iter().any(|i| {
                i.apply_method == "reboot"
                    || i.extra.get("pending-restart").and_then(|v| v.as_bool()) == Some(true)
            });
        if pending_restart {
            let reasons: Vec<&str> = rep
                .reboot_reasons
                .iter()
                .take(3)
                .map(String::as_str)
                .collect();
            let reason_txt = if reasons.is_empty() {
                "kernel or core system update".to_string()
            } else {
                reasons.join(", ")
            };
            u.banner
                .set_title(&format!("Restart to finish: {reason_txt}"));
        }
        u.banner.set_revealed(pending_restart);
    } else {
        u.filter_g.set_visible(false);
        if busy {
            u.hero_title.set_label("Checking for updates…");
            u.hero_sub
                .set_label("Querying package and firmware sources");
        } else {
            u.hero_title.set_label("Not checked yet");
            u.hero_sub
                .set_label("Checking needs no password and changes nothing.");
        }
        u.hero_icon
            .set_icon_name(Some("software-update-available-symbolic"));
        u.hero_icon.remove_css_class("ok");
        u.action_bar.set_visible(false);
        u.banner.set_revealed(false);
    }

    drop(u);

    // Last update failure recovery banner (if the latest apply failed)
    if let Some(ref err_txt) = last_apply_error {
        let g_fail = adw::PreferencesGroup::new();
        g_fail.set_title("Last update failed");
        let r1 = adw::ActionRow::new();
        r1.set_title(if !last_failed_repos.is_empty() {
            "Unreachable repository blocked updates"
        } else {
            "Update stopped before installing"
        });
        r1.set_subtitle(&esc(&truncate_history_text(err_txt, 320)));
        r1.set_subtitle_lines(4);
        r1.set_tooltip_text(Some(err_txt));
        r1.add_prefix(&gtk4::Image::from_icon_name("dialog-warning-symbolic"));
        let dismiss_btn = action_button("Dismiss", "flat", None);
        let ui_dis = Rc::downgrade(ui);
        dismiss_btn.connect_clicked(move |_| {
            let Some(u) = ui_dis.upgrade() else { return };
            {
                let u_ref = u.borrow();
                let mut st = u_ref.state.borrow_mut();
                st.last_apply_error = None;
                st.last_failed_repos.clear();
            }
            render_page(&u);
        });
        r1.add_suffix(&dismiss_btn);
        g_fail.add(&r1);

        if !last_failed_repos.is_empty() {
            if let Some(ref rep) = rep_opt {
                let (retry_items, failing_ids) =
                    items_outside_repos(rep, &last_failed_repos, security_only);
                if !retry_items.is_empty() {
                    let r2 = adw::ActionRow::new();
                    let n = retry_items.len();
                    r2.set_title(&esc(&format!(
                        "Install the other {n} update{} without {}",
                        if n == 1 { "" } else { "s" },
                        last_failed_repos.join(", ")
                    )));
                    let excluded_hosts = if sel_snap.skip_unreachable_repos {
                        asusius_sys::updates_runner::excluded_unreachable_hosts(rep)
                    } else {
                        Vec::new()
                    };
                    if !excluded_hosts.is_empty() {
                        r2.set_subtitle(&esc(&format!(
                            "Excluded from selection (unreachable): {}. Retry skips them now.",
                            excluded_hosts.join(", ")
                        )));
                    } else {
                        r2.set_subtitle(
                            "Unchecks failing repo packages so the rest can install now.",
                        );
                    }
                    r2.set_subtitle_lines(0);
                    let retry_btn =
                        action_button(&format!("Retry ({n})"), "suggested-action", None);
                    let ui_ret = Rc::downgrade(ui);
                    let rep_c = rep.clone();
                    retry_btn.connect_clicked(move |_| {
                        let Some(u) = ui_ret.upgrade() else { return };
                        {
                            let u_ref = u.borrow();
                            let mut st = u_ref.state.borrow_mut();
                            for fid in &failing_ids {
                                st.selection.excluded_ids.insert(fid.clone());
                            }
                            st.last_apply_error = None;
                            st.last_failed_repos.clear();
                        }
                        render_page(&u);
                        confirm_and_apply(&u, &rep_c, retry_items.clone(), false);
                    });
                    r2.add_suffix(&retry_btn);
                    g_fail.add(&r2);
                }
            }
        }
        add_dynamic_group(ui, g_fail);
    }

    // Interrupted dpkg configuration banner
    if let Some(ref rep) = rep_opt {
        let broken = report_dpkg_unconfigured(rep);
        if !broken.is_empty() {
            let g_dpkg = adw::PreferencesGroup::new();
            g_dpkg.set_title("Package configuration interrupted");
            let r = adw::ActionRow::new();
            let n = broken.len();
            r.set_title(&esc(&format!(
                "{n} package{} left unconfigured by a previous transaction",
                if n == 1 { "" } else { "s" }
            )));
            let preview: Vec<&str> = broken.iter().take(6).map(String::as_str).collect();
            let extra_n = broken.len().saturating_sub(preview.len());
            let mut sub = preview.join(", ");
            if extra_n > 0 {
                sub.push_str(&format!(" (+{extra_n} more)"));
            }
            sub.push_str(". Run: sudo dpkg --configure -a");
            r.set_subtitle(&esc(&sub));
            r.set_subtitle_lines(0);
            r.add_prefix(&gtk4::Image::from_icon_name("dialog-warning-symbolic"));
            let copy_btn = action_button("Copy command", "suggested-action", None);
            let toast_fn = Rc::clone(&ui.borrow().ctx.toast);
            copy_btn.connect_clicked(move |b| {
                if let Some(disp) = gdk::Display::default() {
                    disp.clipboard().set_text("sudo dpkg --configure -a");
                    toast_fn("Copied: sudo dpkg --configure -a");
                } else {
                    let _ = b;
                }
            });
            r.add_suffix(&copy_btn);
            g_dpkg.add(&r);
            add_dynamic_group(ui, g_dpkg);
        }

        // Distro-aware non-APT recovery banners (pacman db lock, dnf/rpm transaction, zypper lock)
        for diag in asusius_sys::updates_runner::report_non_apt_recovery_diagnostics(rep) {
            let g_rec = adw::PreferencesGroup::new();
            g_rec.set_title(&esc(&diag.title));
            let r = adw::ActionRow::new();
            let sub = if diag.detail.is_empty() {
                format!("Run: {}", diag.command)
            } else {
                format!("{} Run: {}", diag.detail, diag.command)
            };
            r.set_title(&esc(&diag.manager));
            r.set_subtitle(&esc(&sub));
            r.set_subtitle_lines(0);
            r.add_prefix(&gtk4::Image::from_icon_name("dialog-warning-symbolic"));
            let copy_btn = action_button("Copy command", "suggested-action", None);
            let toast_fn = Rc::clone(&ui.borrow().ctx.toast);
            let cmd = diag.command.clone();
            copy_btn.connect_clicked(move |_| {
                if let Some(disp) = gdk::Display::default() {
                    disp.clipboard().set_text(&cmd);
                    toast_fn(&format!("Copied: {cmd}"));
                }
            });
            r.add_suffix(&copy_btn);
            g_rec.add(&r);
            add_dynamic_group(ui, g_rec);
        }
    }

    // Post-apply verified result summary (deduplicated against pending items)
    let visible_diffs = reconcile_diffs_against_report(&last_diffs, rep_opt.as_ref());
    if !visible_diffs.is_empty() {
        let g_diff = adw::PreferencesGroup::new();
        let n = visible_diffs.len();
        let pending = rep_opt.as_ref().map_or(0, |r| r.update_count());
        let diff_title = if pending > 0 {
            format!("{n} installed · {pending} still pending")
        } else {
            format!("{n} installed · all up to date")
        };
        g_diff.set_title(&esc(&diff_title));
        for d in visible_diffs.iter().take(40) {
            let r = adw::ActionRow::new();
            r.set_title(&esc(&d.name));
            r.set_subtitle(&esc(&format!(
                "{} › {}",
                d.before.as_deref().unwrap_or("none"),
                d.after.as_deref().unwrap_or("removed")
            )));
            g_diff.add(&r);
        }
        add_dynamic_group(ui, g_diff);
    }

    // Per-source groups
    if let Some(ref rep) = rep_opt {
        let mut sorted_sources = rep.sources.clone();
        sorted_sources.sort_by_key(|s| {
            SOURCE_ORDER
                .iter()
                .position(|&x| x == s.source)
                .unwrap_or(99)
        });
        let mut unavailable = Vec::new();
        for src in &sorted_sources {
            if !src.available {
                unavailable.push(src.clone());
                continue;
            }
            if src.source == "system" && src.items.is_empty() {
                continue;
            }
            if security_only && filter_items_security(&src.items, true).is_empty() {
                continue;
            }
            let grp = build_source_group(ui, src, rep, &sel_snap, security_only, bp_level, now);
            add_dynamic_group(ui, grp);
        }

        if !unavailable.is_empty() {
            let g_un = adw::PreferencesGroup::new();
            g_un.set_title("Not available");
            g_un.set_description(Some(
                "Sources this laptop does not have, or that are turned off.",
            ));
            for src in unavailable {
                let reason = if src.source == "repos" {
                    "Repository checks are turned off in the update settings."
                } else {
                    "This update service is unavailable or turned off. Check its installation and try Check Updates again."
                };
                let r = adw::ActionRow::new();
                r.set_title(&esc(source_title(&src.source)));
                r.set_subtitle(reason);
                r.set_subtitle_lines(0);
                let ico = gtk4::Image::from_icon_name(source_icon(&src.source));
                if !src.reason.is_empty() {
                    ico.set_tooltip_text(Some(&src.reason));
                }
                r.add_prefix(&ico);
                g_un.add(&r);
            }
            add_dynamic_group(ui, g_un);
        }
    }

    // History group (isolated refresh + lazy run item expansion)
    refresh_history_group(ui);
}

fn refresh_history_group(ui: &Rc<RefCell<UiRefs>>) {
    let (prefs, old_hist, history, history_loaded, hist_filter, busy) = {
        let mut u = ui.borrow_mut();
        let prefs = u.prefs.clone();
        let old_hist = u.history_group.take();
        let st = u.state.borrow();
        (
            prefs,
            old_hist,
            st.history.clone(),
            st.history_loaded,
            st.hist_filter.clone(),
            st.busy,
        )
    };
    if let Some(hg) = old_hist {
        prefs.remove(&hg);
    }
    let g_hist = build_history_group(
        ui,
        &history,
        history_loaded,
        hist_filter.as_deref(),
        now_unix(),
    );
    g_hist.set_sensitive(!busy);
    prefs.add(&g_hist);
    ui.borrow_mut().history_group = Some(g_hist);
}

fn add_dynamic_group(ui: &Rc<RefCell<UiRefs>>, widget: adw::PreferencesGroup) {
    let (prefs, busy) = {
        let u = ui.borrow();
        let busy = u.state.borrow().busy;
        (u.prefs.clone(), busy)
    };
    widget.set_sensitive(!busy);
    prefs.add(&widget);
    ui.borrow_mut().dynamic_groups.push(widget);
}

fn build_source_group(
    ui: &Rc<RefCell<UiRefs>>,
    src: &SourceResult,
    rep: &UpdatesReport,
    sel: &ApplySelection,
    security_only: bool,
    bp_level: u8,
    now: f64,
) -> adw::PreferencesGroup {
    let show_all = ui
        .borrow()
        .state
        .borrow()
        .show_all_sources
        .contains(&src.source);
    let g = adw::PreferencesGroup::new();
    g.set_title(&esc(source_title(&src.source)));
    let cap = source_caption(src, now);
    if !cap.is_empty() {
        g.set_description(Some(&esc(&cap)));
    }
    wrap_group_title(&g);

    let head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    head.set_valign(gtk4::Align::Center);
    let n_upd = src.items.iter().filter(|i| item_counts(i)).count();
    if n_upd > 0 {
        head.append(&pill_label(&n_upd.to_string(), "accent"));
    }
    let sec = src.items.iter().filter(|i| i.security).count();
    if sec > 0 && bp_level < 3 {
        head.append(&pill_label(&format!("{sec} security"), "err"));
    }

    let has_selectable = src.items.iter().any(item_selectable);
    if has_selectable {
        let btn = action_button("Update", "flat", None);
        btn.set_tooltip_text(Some(&format!(
            "Install selected updates from {}",
            source_title(&src.source)
        )));
        let ui_w = Rc::downgrade(ui);
        let src_name = src.source.clone();
        btn.connect_clicked(move |_| {
            if let Some(u) = ui_w.upgrade() {
                update_source_selected(&u, &src_name);
            }
        });
        head.append(&btn);
    }

    if src.source == "apt" && !rep.preflight.is_empty() {
        let bad_n = rep.preflight.iter().filter(|p| !p.reachable).count();
        let pill = if bad_n > 0 {
            pill_label(&format_unreachable_repos_label(bad_n), "warn")
        } else if rep.preflight.len() == 1 {
            pill_label("1 repo OK", "ok")
        } else {
            pill_label(&format!("{} repos OK", rep.preflight.len()), "ok")
        };
        let mut tip: Vec<String> = rep
            .preflight
            .iter()
            .map(|p| {
                if p.reachable {
                    format!("{} ({} ms)", p.host, p.latency_ms)
                } else {
                    format!(
                        "{}: {}",
                        p.host,
                        p.error.as_deref().unwrap_or("unreachable")
                    )
                }
            })
            .collect();
        if let Some(ref note) = rep.metadata_refresh_note {
            if !note.trim().is_empty() {
                tip.push(note.clone());
            }
        }
        if !tip.is_empty() {
            pill.set_tooltip_text(Some(&tip.join("\n")));
        }
        if bp_level < 3 {
            head.append(&pill);
        }
        ui.borrow_mut().apt_probe_pill = Some(pill);
    }
    if bp_level >= 3 && (sec > 0 || (src.source == "apt" && !rep.preflight.is_empty())) {
        let mut extra = Vec::new();
        if !cap.is_empty() {
            extra.push(cap);
        }
        if sec > 0 {
            extra.push(format!("{sec} security"));
        }
        if src.source == "apt" && !rep.preflight.is_empty() {
            let bad_n = rep.preflight.iter().filter(|p| !p.reachable).count();
            if bad_n > 0 {
                extra.push(format_unreachable_repos_label(bad_n));
            } else {
                let n = rep.preflight.len();
                extra.push(if n == 1 {
                    "1 repo OK".into()
                } else {
                    format!("{n} repos OK")
                });
            }
        }
        g.set_description(Some(&esc(&extra.join(" · "))));
    }
    g.set_header_suffix(Some(&head));

    if !src.error.is_empty() {
        let r = adw::ActionRow::new();
        r.set_title("Could not check");
        r.set_subtitle(
            "The update service did not return a complete list. Try Check Updates again; point at the warning icon for technical details.",
        );
        r.set_subtitle_lines(0);
        let ico = gtk4::Image::from_icon_name("dialog-warning-symbolic");
        ico.set_tooltip_text(Some(&src.error));
        r.add_prefix(&ico);
        g.add(&r);
    }

    if src.items.is_empty() && src.error.is_empty() {
        g.add(&info_row(
            "Up to date",
            "Nothing to install from here.",
            "emblem-ok-symbolic",
        ));
        return g;
    }

    let mut ordered: Vec<&UpdateItem> = filter_items_security(&src.items, security_only);
    ordered.sort_by(|a, b| {
        item_is_waiting(a)
            .cmp(&item_is_waiting(b))
            .then_with(|| (!a.security).cmp(&(!b.security)))
            .then_with(|| (a.kind != "kernel").cmp(&(b.kind != "kernel")))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
    });

    let limit = if show_all {
        ordered.len()
    } else {
        INITIAL_ROWS
    };
    for item in ordered.iter().take(limit) {
        g.add(&build_item_row(ui, rep, item, sel, bp_level));
    }
    if ordered.len() > limit {
        let more_n = ordered.len() - limit;
        let more_row = adw::ActionRow::new();
        more_row.set_title(&format!("and {more_n} more available"));
        more_row.set_subtitle("All pending items are included when you choose Update.");
        more_row.set_subtitle_lines(0);
        more_row.add_prefix(&gtk4::Image::from_icon_name("view-more-symbolic"));
        let show_btn = action_button(&format!("Show all {}", ordered.len()), "flat", None);
        let ui_w = Rc::downgrade(ui);
        let src_key = src.source.clone();
        show_btn.connect_clicked(move |_| {
            let Some(u) = ui_w.upgrade() else { return };
            u.borrow()
                .state
                .borrow_mut()
                .show_all_sources
                .insert(src_key.clone());
            render_page(&u);
        });
        more_row.add_suffix(&show_btn);
        g.add(&more_row);
    }
    g
}

fn build_item_row(
    ui: &Rc<RefCell<UiRefs>>,
    rep: &UpdatesReport,
    item: &UpdateItem,
    sel: &ApplySelection,
    bp_level: u8,
) -> adw::ExpanderRow {
    let sub = item_subtitle(item);
    let row = adw::ExpanderRow::new();
    row.set_title(&esc(&item.name));
    if !sub.is_empty() {
        row.set_subtitle(&esc(&sub));
        row.set_tooltip_text(Some(&sub));
    }
    row.set_subtitle_lines(0);

    let unreachable_host = if sel.skip_unreachable_repos {
        item_unreachable_host(rep, item)
    } else {
        None
    };

    if item_selectable(item) {
        let cb = gtk4::CheckButton::new();
        cb.set_valign(gtk4::Align::Center);
        if let Some(host) = unreachable_host {
            cb.set_active(false);
            cb.set_sensitive(false);
            cb.set_tooltip_text(Some(&format!(
                "Skipped because {host} is unreachable (change in Update settings)"
            )));
        } else {
            cb.set_active(!sel.excluded_ids.contains(&item.id));
            cb.set_tooltip_text(Some(&format!("Include {} in Update", item.name)));
            let ui_w = Rc::downgrade(ui);
            let iid = item.id.clone();
            cb.connect_toggled(move |b| {
                let Some(u) = ui_w.upgrade() else { return };
                toggle_item_selection(
                    &mut u.borrow().state.borrow_mut().selection.excluded_ids,
                    &iid,
                    b.is_active(),
                );
                sync_selection_controls(&u);
            });
        }
        row.add_prefix(&cb);
    }

    let narrow = bp_level >= 2;
    let compact = bp_level >= 3;
    if unreachable_host.is_some() && !compact {
        row.add_suffix(&pill_label("Unreachable", "warn"));
    }
    let bl = item.blocker();
    if let Some(b_obj) = bl {
        let code = b_obj
            .get("blocker")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let title = b_obj
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Kept back");
        let lbl_txt = if narrow { blocker_short(code) } else { title };
        row.add_suffix(&pill_label(lbl_txt, blocker_tone(code)));
    }
    if item.security && !compact {
        row.add_suffix(&pill_label("Security", "err"));
    }
    if item.needs_reboot && !compact {
        row.add_suffix(&pill_label("Restart required", "warn"));
    }

    // Lightweight placeholder keeps the expander arrow visible while deferring
    // heavy child rows (details, CVE pills, changelog, CLI hint) until expanded.
    let placeholder = adw::ActionRow::new();
    placeholder.set_title("Loading details…");
    row.add_row(&placeholder);
    row.set_enable_expansion(true);

    let populated = Rc::new(Cell::new(false));
    let ui_exp = Rc::downgrade(ui);
    let item_c = item.clone();
    row.connect_expanded_notify(move |exp_row| {
        if !exp_row.is_expanded() || populated.get() {
            return;
        }
        let Some(u) = ui_exp.upgrade() else { return };
        populated.set(true);
        exp_row.remove(&placeholder);
        populate_item_details(&u, exp_row, &item_c);
    });

    row
}

fn populate_item_details(ui: &Rc<RefCell<UiRefs>>, row: &adw::ExpanderRow, item: &UpdateItem) {
    let bl = item.blocker();
    let compact = ui.borrow().state.borrow().breakpoint_level >= 3;
    let mut details = Vec::new();
    let kind_label = if item.kind == "kernel" {
        Some("Kernel package")
    } else if item.kind == "driver" {
        Some("Driver package")
    } else if item
        .extra
        .get("bios")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || item.kind == "bios"
    {
        Some("BIOS firmware")
    } else if item
        .extra
        .get("ec")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || item.kind == "ec"
    {
        Some("EC firmware")
    } else {
        None
    };
    if let Some(kl) = kind_label {
        details.push(kl.to_string());
    }
    if compact {
        if item.security {
            details.push("Security update.".to_string());
        }
        if item.needs_reboot {
            details.push("Restart needed after installing.".to_string());
        }
    }
    if !item.description.is_empty() {
        details.push(item.description.clone());
    }
    if let Some(det) = item.extra.get("details").and_then(|v| v.as_str()) {
        if !det.is_empty() {
            details.push(det.to_string());
        }
    }
    if let Some(notes) = item.extra.get("release_notes").and_then(|v| v.as_str()) {
        if !notes.is_empty() && notes != item.description {
            details.push(notes.to_string());
        }
    }
    if let Some(origin) = item_repo(item) {
        details.push(format!("From {origin}"));
    }
    if let Some(arr) = item.extra.get("issues").and_then(|v| v.as_array()) {
        let joined = details.join("\n");
        let issues: Vec<&str> = arr
            .iter()
            .filter_map(|x| x.as_str())
            .filter(|s| !joined.contains(*s))
            .collect();
        if !issues.is_empty() {
            details.push(format!("Fixes {}", issues.join(", ")));
        }
    }
    if let Some(b_obj) = bl {
        if let Some(reason) = b_obj.get("reason").and_then(|v| v.as_str()) {
            details.push(reason.to_string());
        }
    } else if item
        .extra
        .get("held")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        details.push("Held back by apt (phased rollout or a dependency change).".into());
    }
    if item
        .extra
        .get("require_ac")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        details.push("Needs the charger connected.".into());
    }

    let body_row = adw::ActionRow::new();
    body_row.set_title(if details.is_empty() {
        "No details"
    } else {
        "Details"
    });
    body_row.set_subtitle(&esc(&details.join("\n")));
    body_row.set_subtitle_lines(0);
    body_row.add_css_class("property");

    let fixable = bl
        .and_then(|b| b.get("fixable"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if fixable {
        let btn = action_button("Install with dependencies", "suggested-action", None);
        let ui_w = Rc::downgrade(ui);
        let it_c = item.clone();
        btn.connect_clicked(move |_| {
            if let Some(u) = ui_w.upgrade() {
                update_single_item(&u, it_c.clone(), true);
            }
        });
        body_row.add_suffix(&btn);
    } else if item_is_waiting(item) {
        // Held or phased: show reason and terminal command only
    } else if !matches!(item.apply_method.as_str(), "reboot" | "git" | "none") {
        let btn = action_button("Update", "", None);
        let ui_w = Rc::downgrade(ui);
        let it_c = item.clone();
        btn.connect_clicked(move |_| {
            if let Some(u) = ui_w.upgrade() {
                update_single_item(&u, it_c.clone(), false);
            }
        });
        body_row.add_suffix(&btn);
    } else if item.apply_method == "reboot" {
        let btn = action_button("Restart…", "", None);
        let ui_w = Rc::downgrade(ui);
        btn.connect_clicked(move |_| {
            if let Some(u) = ui_w.upgrade() {
                prompt_restart(&u);
            }
        });
        body_row.add_suffix(&btn);
    }
    row.add_row(&body_row);

    // Inline CVE / Advisory clickable links if present in description/issues
    let inline_advs = extract_security_advisories(&details.join(" "));
    if !inline_advs.is_empty() {
        let adv_row = adw::ActionRow::new();
        adv_row.set_title("Security advisories");
        let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        bx.set_valign(gtk4::Align::Center);
        for a in inline_advs.iter().take(2) {
            let link = gtk4::LinkButton::with_label(&a.url, &a.id);
            link.add_css_class("pill");
            link.add_css_class("err");
            bx.append(&link);
        }
        adv_row.add_suffix(&bx);
        row.add_row(&adv_row);
    }

    if item.source == "apt" && item.apply_method == "packagekit" {
        let cl = adw::ActionRow::new();
        cl.set_title(&esc("Changelog & CVEs"));
        cl.set_subtitle("Inspect recent package changelog and advisory IDs");
        cl.set_subtitle_lines(0);
        let btn = action_button("View", "flat", None);
        let hub = Rc::clone(&ui.borrow().ctx.hub);
        let it_c = item.clone();
        btn.connect_clicked(move |_| {
            hub.send(GuiCommand::FetchChangelog(it_c.clone()));
        });
        cl.add_suffix(&btn);
        row.add_row(&cl);
    }

    if let Some(cmd_str) = bl
        .and_then(|b| b.get("command"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        let cmd_row = adw::ActionRow::new();
        cmd_row.set_title("In a terminal, this is what would take it:");
        cmd_row.set_subtitle(&esc(cmd_str));
        cmd_row.set_subtitle_lines(0);
        cmd_row.add_css_class("property");
        let copy = gtk4::Button::from_icon_name("edit-copy-symbolic");
        copy.set_valign(gtk4::Align::Center);
        copy.set_tooltip_text(Some("Copy the command"));
        a11y_name(&copy, "Copy update command");
        let toast_c = Rc::clone(&ui.borrow().ctx.toast);
        let cmd_owned = cmd_str.to_string();
        copy.connect_clicked(move |_| copy_to_clipboard(&cmd_owned, &toast_c));
        cmd_row.add_suffix(&copy);
        row.add_row(&cmd_row);
    }
}

trait BlockerExt {
    fn blocker(&self) -> Option<&serde_json::Map<String, serde_json::Value>>;
}

impl BlockerExt for UpdateItem {
    fn blocker(&self) -> Option<&serde_json::Map<String, serde_json::Value>> {
        self.extra.get("blocker").and_then(|v| v.as_object())
    }
}

fn build_history_group(
    ui: &Rc<RefCell<UiRefs>>,
    all_runs: &[UpdateRunRecord],
    history_loaded: bool,
    hist_filter: Option<&str>,
    now: f64,
) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::new();
    g.set_title("History");
    g.set_description(Some(
        "Every update run this app made, and updates it noticed from elsewhere (unattended-upgrades, GNOME Software, a terminal).",
    ));

    let mut hist_sources: Vec<&'static str> = Vec::new();
    for extra in ["dnf", "pacman", "zypper"] {
        if all_runs
            .iter()
            .any(|r| r.items.iter().any(|i| i.source == extra))
        {
            hist_sources.push(extra);
        }
    }
    hist_sources.extend_from_slice(HIST_SOURCES);
    let mut labels = vec!["All sources".to_string()];
    for s in &hist_sources {
        labels.push(source_title(s).to_string());
    }
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let filt = gtk4::DropDown::from_strings(&refs);
    filt.set_valign(gtk4::Align::Center);
    filt.set_focusable(true);
    a11y_name(&filt, "Filter history by source");
    if let Some(f) = hist_filter {
        if let Some(pos) = hist_sources.iter().position(|&s| s == f) {
            filt.set_selected((pos + 1) as u32);
        }
    }
    let ui_w = Rc::downgrade(ui);
    filt.connect_selected_notify(move |dd| {
        let Some(u) = ui_w.upgrade() else { return };
        let i = dd.selected() as usize;
        let next = if i == 0 {
            None
        } else {
            hist_sources.get(i - 1).map(|s| (*s).to_string())
        };
        let changed = {
            let u_ref = u.borrow();
            let mut st = u_ref.state.borrow_mut();
            if st.hist_filter == next {
                false
            } else {
                st.hist_filter = next;
                true
            }
        };
        if changed {
            let ui_idle = Rc::downgrade(&u);
            glib::idle_add_local_once(move || {
                if let Some(u2) = ui_idle.upgrade() {
                    refresh_history_group(&u2);
                }
            });
        }
    });
    g.set_header_suffix(Some(&filt));

    let filtered: Vec<UpdateRunRecord> = if let Some(src) = hist_filter {
        all_runs
            .iter()
            .filter_map(|r| {
                let items: Vec<_> = r
                    .items
                    .iter()
                    .filter(|i| i.source == src)
                    .cloned()
                    .collect();
                if items.is_empty() {
                    None
                } else {
                    let mut copy = r.clone();
                    copy.items = items;
                    Some(copy)
                }
            })
            .collect()
    } else {
        all_runs.to_vec()
    };

    // Since yesterday banner
    let since_ts = now - 86400.0;
    let mut recent_names = Vec::new();
    for r in &filtered {
        let ts = if r.finished_ts > 0.0 {
            r.finished_ts
        } else {
            r.started_ts
        };
        if ts >= since_ts {
            for it in &r.items {
                if it.error.is_none() && it.status != "failed" && it.status != "error" {
                    recent_names.push(it.name.clone());
                }
            }
        }
    }
    if !recent_names.is_empty() {
        let preview: Vec<&str> = recent_names.iter().take(6).map(String::as_str).collect();
        let more = recent_names.len().saturating_sub(6);
        let mut sub = preview.join(", ");
        if more > 0 {
            sub.push_str(&format!(" and {more} more"));
        }
        g.add(&info_row(
            &format!("Since yesterday: {} updated", recent_names.len()),
            &sub,
            "emblem-ok-symbolic",
        ));
    }

    if filtered.is_empty() {
        g.add(&info_row(
            if history_loaded {
                "No runs recorded yet"
            } else {
                "Loading history…"
            },
            "Update runs from this app will be listed here, newest first.",
            "document-open-recent-symbolic",
        ));
        return g;
    }

    // `UpdatesHistoryStore::read` already returns newest-first!
    for (idx, r) in filtered.iter().take(15).enumerate() {
        let ts = if r.finished_ts > 0.0 {
            r.finished_ts
        } else {
            r.started_ts
        };
        let when = fmt_local_hm(ts);
        let trig = match r.trigger.as_str() {
            "manual" => "run from Asusius",
            "automatic" => "automatic",
            "detected" => "installed outside Asusius",
            other if !other.is_empty() => other,
            _ => "run",
        };
        let dur_s = (r.finished_ts - r.started_ts).max(0.0);
        let dur = if dur_s >= 0.5 {
            format!(" · {:.0} s", dur_s)
        } else {
            String::new()
        };
        let sub = format!("{when} · {trig}{dur}");
        let ok_n = r
            .items
            .iter()
            .filter(|i| i.error.is_none() && i.status != "failed" && i.status != "error")
            .count();
        let fail_n = r.items.len().saturating_sub(ok_n);
        let title = if r.trigger == "detected" {
            format!("{ok_n} updated outside Asusius")
        } else if r.items.is_empty() {
            "Nothing to install".into()
        } else {
            format!("{ok_n} of {} installed", r.items.len())
        };

        let row = adw::ExpanderRow::new();
        row.set_title(&esc(&title));
        row.set_subtitle(&esc(&sub));
        row.set_subtitle_lines(2);
        if fail_n > 0 {
            row.add_suffix(&pill_label(&format!("{fail_n} failed"), "err"));
        } else if !r.items.is_empty() {
            row.add_suffix(&pill_label("OK", "ok"));
        }
        if r.reboot_required {
            row.add_suffix(&pill_label("Restart", "warn"));
        }
        if !r.items.is_empty() {
            let placeholder = adw::ActionRow::new();
            placeholder.set_title("Loading run items…");
            row.add_row(&placeholder);
            row.set_enable_expansion(true);

            let populated = Rc::new(Cell::new(false));
            let run_items = r.items.clone();
            row.connect_expanded_notify(move |exp_row| {
                if !exp_row.is_expanded() || populated.get() {
                    return;
                }
                populated.set(true);
                exp_row.remove(&placeholder);
                populate_history_run_rows(exp_row, &run_items);
            });
        } else {
            row.set_enable_expansion(false);
        }
        if idx == 0 && r.finished_ts > now - 300.0 && !r.items.is_empty() {
            row.set_expanded(true);
        }
        g.add(&row);
    }

    g.add(&info_row(
        "",
        "asusius updates history --since 7d shows the same list in a terminal.",
        "dialog-information-symbolic",
    ));
    g
}

fn build_history_item_row(it: &UpdateRunItem, omit_shared_err: bool) -> adw::ActionRow {
    let target_ver = if it.status == "unverified" {
        it.requested_version
            .as_deref()
            .or(it.reported_version.as_deref())
            .unwrap_or("?")
    } else {
        it.new_version
            .as_deref()
            .or(it.observed_version.as_deref())
            .unwrap_or("?")
    };
    let mut text = if it.status == "unverified" {
        format!(
            "{} › {target_ver} (version unverified)",
            it.old_version.as_deref().unwrap_or("?"),
        )
    } else {
        format!(
            "{} › {target_ver}",
            it.old_version.as_deref().unwrap_or("?"),
        )
    };
    let mut tooltip: Option<&str> = None;
    if let Some(ref err) = it.error {
        let trimmed = err.trim();
        if !omit_shared_err && !trimmed.is_empty() {
            let short = truncate_history_text(trimmed, 200);
            if short.len() < trimmed.len() {
                tooltip = Some(trimmed);
            }
            text.push('\n');
            text.push_str(&short);
        }
    }
    let ir = adw::ActionRow::new();
    ir.set_title(&esc(&it.name));
    ir.set_subtitle(&esc(&text));
    ir.set_subtitle_lines(3);
    if let Some(full) = tooltip {
        ir.set_tooltip_text(Some(full));
    }
    let (lbl, tone) = if it.error.is_some() || it.status == "failed" || it.status == "error" {
        ("Failed", "err")
    } else if it.status == "skipped" {
        ("Skipped", "dim")
    } else if it.status == "pending" {
        ("Pending", "warn")
    } else if it.status == "unverified" {
        ("Finished · version unverified", "warn")
    } else if it.status == "restart" {
        ("Pending restart", "ok")
    } else {
        ("Installed", "ok")
    };
    ir.add_suffix(&pill_label(lbl, tone));
    ir
}

fn populate_history_run_rows(row: &adw::ExpanderRow, items: &[UpdateRunItem]) {
    let common_err = shared_run_error(items);
    if let Some(ref err_txt) = common_err {
        let err_row = adw::ActionRow::new();
        err_row.set_title("Error details");
        let short = truncate_history_text(err_txt, 360);
        err_row.set_subtitle(&esc(&short));
        err_row.set_subtitle_lines(4);
        if short != *err_txt {
            err_row.set_tooltip_text(Some(err_txt));
        }
        err_row.add_prefix(&gtk4::Image::from_icon_name("dialog-warning-symbolic"));
        row.add_row(&err_row);
    }

    let omit_shared = common_err.is_some();
    for it in items.iter().take(HISTORY_INITIAL_ITEMS) {
        row.add_row(&build_history_item_row(it, omit_shared));
    }

    if items.len() > HISTORY_INITIAL_ITEMS {
        let remaining = items.len() - HISTORY_INITIAL_ITEMS;
        let more_row = adw::ActionRow::new();
        more_row.set_title(&format!(
            "and {remaining} more package{} in this run",
            if remaining == 1 { "" } else { "s" }
        ));
        more_row.set_subtitle("Click to expand the rest of this update run.");
        more_row.set_subtitle_lines(2);
        let btn = action_button(&format!("Show all {}", items.len()), "flat", None);
        let exp_w = row.downgrade();
        let more_w = more_row.downgrade();
        let rest_items = items[HISTORY_INITIAL_ITEMS..].to_vec();
        btn.connect_clicked(move |_| {
            let Some(exp_row) = exp_w.upgrade() else {
                return;
            };
            if let Some(mr) = more_w.upgrade() {
                exp_row.remove(&mr);
            }
            for it in &rest_items {
                exp_row.add_row(&build_history_item_row(it, omit_shared));
            }
        });
        more_row.add_suffix(&btn);
        row.add_row(&more_row);
    }
}

#[cfg(test)]
mod tests {
    use super::battery_block;
    use asusius_sys::sampler::TelemetrySnapshot;

    #[test]
    fn b1_battery_block_rejects_missing_and_unknown_power_telemetry() {
        assert_eq!(
            battery_block(None).as_deref(),
            Some("Waiting for power information")
        );

        let mut snap = TelemetrySnapshot::default();
        snap.battery.present = true;
        snap.battery.on_ac = None;
        snap.battery.status = Some("Not charging".into());
        snap.battery.percent = Some(80);
        assert_eq!(
            battery_block(Some(&snap)).as_deref(),
            Some("Waiting for power information")
        );

        snap.battery.on_ac = Some(true);
        snap.battery.percent = None;
        assert_eq!(
            battery_block(Some(&snap)).as_deref(),
            Some("Waiting for power information")
        );

        snap.battery.percent = Some(20);
        assert!(battery_block(Some(&snap))
            .unwrap()
            .contains("charge above 30%"));

        snap.battery.percent = Some(80);
        assert_eq!(battery_block(Some(&snap)), None);
    }

    #[test]
    fn reconcile_diffs_drops_items_still_pending_at_same_target_version() {
        use super::{reconcile_diffs_against_report, report_dpkg_unconfigured};
        use asusius_core::models::{SourceResult, UpdateItem};
        use asusius_sys::updates_runner::{UpdatesReport, VersionDiff};
        use std::collections::BTreeMap;

        let pending_item = UpdateItem {
            id: "apt:libc6:i386".into(),
            source: "apt".into(),
            name: "libc6:i386".into(),
            current: Some("2.39-0ubuntu8.13".into()),
            available: Some("2.39-0ubuntu8.14".into()),
            size: None,
            security: false,
            description: String::new(),
            needs_reboot: true,
            apply_method: "packagekit".into(),
            kind: "system".into(),
            extra: BTreeMap::from([("arch".into(), serde_json::json!("i386"))]),
        };
        let rep = UpdatesReport {
            checked_ts: 1.0,
            sources: vec![SourceResult {
                source: "apt".into(),
                available: true,
                reason: String::new(),
                error: String::new(),
                items: vec![pending_item],
                info: BTreeMap::from([(
                    "dpkg_unconfigured".into(),
                    serde_json::json!(["linux-image-6.8.0-163-generic"]),
                )]),
                duration_s: 0.1,
            }],
            ..Default::default()
        };
        let diffs = vec![
            VersionDiff {
                id: "apt:libc6:i386:i386".into(),
                name: "libc6:i386".into(),
                before: Some("2.39-0ubuntu8.13".into()),
                after: Some("2.39-0ubuntu8.14".into()),
            },
            VersionDiff {
                id: "apt:curl:amd64".into(),
                name: "curl".into(),
                before: Some("8.5.0-1".into()),
                after: Some("8.5.0-2".into()),
            },
        ];
        let cleaned = reconcile_diffs_against_report(&diffs, Some(&rep));
        assert_eq!(cleaned.len(), 1);
        assert_eq!(cleaned[0].name, "curl");
        assert_eq!(
            report_dpkg_unconfigured(&rep),
            vec!["linux-image-6.8.0-163-generic".to_string()]
        );
    }
}
