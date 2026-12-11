// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Agent Access page: MCP permissions, standing approvals (up to 24h), live Pending
//! Approvals queue with high-risk confirmation & unverified-reason attribution, unified
//! `agent-audit.log` viewer, Revoke All kill-switch, and client config snippet copy.

use std::cell::{Cell, RefCell};
use std::env;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use asusius_core::mcp::{
    access_path, append_owner_audit, approvals_path, audit_path, decide_approval,
    revoke_all_and_cancel, AccessLevel, AgentAccess, AgentStoreSnapshot, AgentStoreWatcher,
    ApprovalEntry,
};
use gtk4::gdk;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use serde_json::{json, Value};

use crate::pages::{
    a11y_name, action_button, clear_listbox, clear_pref_group_rows, confirm_dialog, esc, info_row,
    pill_label, prefs_scroll_page, PageContext,
};
use crate::shell::PageWidget;

const PAGE_LEVELS: [AccessLevel; 3] = [
    AccessLevel::Read,
    AccessLevel::ControlBasic,
    AccessLevel::ControlAll,
];

const DURATIONS: [(&str, f64); 4] = [
    ("15 minutes", 15.0 * 60.0),
    ("1 hour", 3600.0),
    ("4 hours", 4.0 * 3600.0),
    ("24 hours", 24.0 * 3600.0),
];

const AUDIT_ROWS: usize = 50;
const ROW_PX: i32 = 58;
const POLL_SECS: u32 = 2;
const FORCE_EVERY_TICKS: u32 = 15;

fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn level_title(lvl: AccessLevel) -> &'static str {
    match lvl {
        AccessLevel::None => "No access",
        AccessLevel::Read => "Read only",
        AccessLevel::ControlBasic => "Basic control",
        AccessLevel::ControlAll => "Full control",
    }
}

fn level_help(lvl: AccessLevel) -> &'static str {
    match lvl {
        AccessLevel::Read | AccessLevel::None => {
            "Status, telemetry, processes, fan curves. Nothing can be changed."
        }
        AccessLevel::ControlBasic => {
            "Also profile, charge limit and keyboard. Every change is a dry run until you approve it."
        }
        AccessLevel::ControlAll => {
            "Also fan curves, GPU mode, power limits and restore defaults, once high-risk tools are on. Those are approved one call at a time."
        }
    }
}

fn format_remaining(seconds: f64) -> String {
    let s = seconds.max(0.0).floor() as u64;
    let h = s / 3600;
    let m = (s % 3600) / 60;
    if h > 0 {
        format!("{h} h {m:02} min")
    } else {
        format!("{} min", m.max(1))
    }
}

fn fmt_local_hm(ts: f64) -> String {
    if ts <= 0.0 || !ts.is_finite() {
        return String::new();
    }
    glib::DateTime::from_unix_local(ts.round() as i64)
        .ok()
        .and_then(|dt| dt.format("%H:%M").ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn ago_text(ts: f64, now: f64) -> String {
    if ts <= 0.0 || !ts.is_finite() {
        return String::new();
    }
    let s = (now - ts).max(0.0) as u64;
    if s < 60 {
        "just now".into()
    } else if s < 3600 {
        format!("{} min ago", s / 60)
    } else {
        fmt_local_hm(ts)
    }
}

fn standing_text(acc: &AgentAccess, now: f64) -> String {
    match acc.active_standing(now) {
        None => "Off: you approve each change".into(),
        Some(g) => {
            let until = fmt_local_hm(g.expires_at);
            let rem = format_remaining(g.expires_at - now);
            format!("Basic changes approved until {until} ({rem} left)")
        }
    }
}

fn master_subtitle(acc: &AgentAccess, now: f64) -> String {
    if let Some(ref err) = acc.error {
        return format!("agent.json has an error, so all access is off: {err}");
    }
    if !acc.enabled {
        return "Off: every request from an agent is refused".into();
    }
    level_title(acc.effective_level(now)).into()
}

fn decision_pill(dec: &str) -> (&str, &str) {
    match dec {
        "ok" => ("Read", "dim"),
        "dry_run" => ("Dry run", "dim"),
        "pending" => ("Asked you", "gold"),
        "executed" => ("Changed", "accent"),
        "denied" | "refused" => ("Refused", "gold"),
        "invalid" => ("Invalid", "dim"),
        "rate_limited" => ("Rate limited", "gold"),
        "error" => ("Failed", "err"),
        "grant" => ("Granted", "accent"),
        "revoke" | "revoked" => ("Revoked", "gold"),
        "approve" => ("Approved", "accent"),
        "deny" => ("Denied", "gold"),
        other if !other.is_empty() => (other, "dim"),
        _ => ("Logged", "dim"),
    }
}

fn process_label_from_val(v: &Value) -> String {
    let Some(proc_obj) = v.get("process").and_then(|p| p.as_object()) else {
        return String::new();
    };
    let exe = proc_obj
        .get("executable")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim();
    let pid = proc_obj
        .get("pid")
        .and_then(|x| {
            x.as_u64()
                .map(|n| n.to_string())
                .or_else(|| x.as_str().map(ToString::to_string))
        })
        .unwrap_or_default();
    if exe.is_empty() && pid.is_empty() {
        return String::new();
    }
    if pid.is_empty() {
        format!("Launcher: {exe}")
    } else {
        format!("Launcher: {exe} (PID {pid})")
    }
}

fn launcher_from_entry(entry: &ApprovalEntry) -> String {
    if !entry.session.trim().is_empty() {
        // Check if session encodes launcher/pid info or JSON
        if let Ok(v) = serde_json::from_str::<Value>(&entry.session) {
            let lbl = process_label_from_val(&json!({ "process": v }));
            if !lbl.is_empty() {
                return lbl;
            }
        }
        return format!("Session: {}", entry.session.trim());
    }
    String::new()
}

fn client_config_snippet() -> String {
    let mut cmd = "asusius".to_string();
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let cand = dir.join("asusius");
            if cand.is_file() {
                cmd = cand.to_string_lossy().into_owned();
                break;
            }
        }
    }
    if cmd == "asusius" {
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            let local_bin = home.join(".local/bin/asusius");
            if local_bin.is_file() {
                cmd = local_bin.to_string_lossy().into_owned();
            }
        }
    }
    serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "asusius": {
                "command": cmd,
                "args": ["mcp"],
            }
        }
    }))
    .unwrap_or_default()
}

struct UiRefs {
    ctx: PageContext,
    master_sw: adw::SwitchRow,
    level_dd: adw::ComboRow,
    level_help_row: adw::ActionRow,
    high_sw: adw::SwitchRow,
    st_row: adw::ActionRow,
    st_dur: gtk4::DropDown,
    st_btn: gtk4::Button,
    pending_grp: adw::PreferencesGroup,
    pending_empty: adw::ActionRow,
    pending_rows: RefCell<Vec<gtk4::Widget>>,
    activity_list: gtk4::ListBox,
    activity_sw: gtk4::ScrolledWindow,
    activity_empty: adw::ActionRow,
    watcher: RefCell<AgentStoreWatcher>,
    acc: RefCell<AgentAccess>,
    poll_timer: RefCell<Option<glib::SourceId>>,
    ticks: Cell<u32>,
    quiet: Cell<bool>,
}

pub struct AgentPage {
    root: adw::PreferencesPage,
    ui: Rc<UiRefs>,
}

impl AgentPage {
    pub fn new(ctx: PageContext) -> Self {
        let acc = AgentAccess::load_or_default(&access_path());

        // 1. Access group
        let access_g = adw::PreferencesGroup::new();
        access_g.set_title("AI Assistant access");
        access_g.set_description(Some(
            "Let AI coding assistants and local scripts read laptop stats or propose safe adjustments. Reads work by default; every setting change waits for your approval first, and every action is logged.",
        ));
        let revoke_btn = action_button("Revoke all", "destructive-action", None);
        revoke_btn.set_tooltip_text(Some(
            "Turn off assistant access immediately, cancel waiting prompts, and clear temporary approvals",
        ));
        access_g.set_header_suffix(Some(&revoke_btn));

        let master_sw = adw::SwitchRow::new();
        master_sw.set_title("Allow AI assistant access");
        master_sw.add_prefix(&gtk4::Image::from_icon_name("channel-secure-symbolic"));
        access_g.add(&master_sw);

        let level_titles: Vec<&str> = PAGE_LEVELS.iter().map(|&l| level_title(l)).collect();
        let level_dd = adw::ComboRow::new();
        level_dd.set_title("Access level");
        level_dd.set_model(Some(&gtk4::StringList::new(&level_titles)));
        access_g.add(&level_dd);

        let level_help_row = info_row("About this level", "", "dialog-information-symbolic");
        access_g.add(&level_help_row);

        let high_sw = adw::SwitchRow::new();
        high_sw.set_title("High-risk hardware actions");
        high_sw.set_subtitle(
            "Fan curves, GPU mode, power limits, and factory defaults. Even when auto-approval is on, each request asks you first.",
        );
        high_sw.set_subtitle_lines(0);
        access_g.add(&high_sw);

        // 2. Pending approvals group
        let pending_g = adw::PreferencesGroup::new();
        pending_g.set_title("Waiting for your approval");
        pending_g.set_description(Some(
            "Requests preview exact values before anything changes on your hardware.",
        ));
        let pending_empty = info_row(
            "Nothing waiting",
            "Requests from connected assistants appear here and in system notifications.",
            "emblem-ok-symbolic",
        );
        pending_g.add(&pending_empty);

        // 3. Standing approval group
        let standing_g = adw::PreferencesGroup::new();
        standing_g.set_title("Temporary auto-approval");
        standing_g.set_description(Some(
            "Allow routine tweaks (profiles, keyboard brightness) without prompting. High-risk hardware changes always ask.",
        ));
        let st_row = adw::ActionRow::new();
        st_row.set_title("Standing approval");
        st_row.set_subtitle_lines(0);
        st_row.add_prefix(&gtk4::Image::from_icon_name("alarm-symbolic"));
        let dur_labels: Vec<&str> = DURATIONS.iter().map(|(l, _)| *l).collect();
        let st_dur = gtk4::DropDown::from_strings(&dur_labels);
        st_dur.set_valign(gtk4::Align::Center);
        st_dur.set_selected(1); // default 1 hour
        st_dur.set_focusable(true);
        a11y_name(&st_dur, "Standing approval duration");
        let st_btn = action_button("Allow", "suggested-action", None);
        st_row.add_suffix(&st_dur);
        st_row.add_suffix(&st_btn);
        standing_g.add(&st_row);

        // 4. Activity (Audit log) group
        let activity_g = adw::PreferencesGroup::new();
        activity_g.set_title("Activity log");
        activity_g.set_description(Some("Recent requests and decisions, newest first."));
        let activity_list = gtk4::ListBox::new();
        activity_list.set_selection_mode(gtk4::SelectionMode::None);
        activity_list.add_css_class("boxed-list");
        let activity_sw = gtk4::ScrolledWindow::new();
        activity_sw.set_child(Some(&activity_list));
        activity_sw.set_propagate_natural_height(true);
        activity_sw.set_max_content_height(5 * ROW_PX);
        activity_sw.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        activity_g.add(&activity_sw);

        let activity_empty = info_row(
            "No activity yet",
            "Connect an AI assistant to inspect read or write history.",
            "document-open-recent-symbolic",
        );
        activity_g.add(&activity_empty);

        // 5. Connect an assistant group
        let connect_g = adw::PreferencesGroup::new();
        connect_g.set_title("Connect an AI assistant");
        let cmd_row = adw::ActionRow::new();
        cmd_row.set_title("MCP server command");
        cmd_row.set_subtitle("asusius mcp");
        cmd_row.add_css_class("property");
        cmd_row.add_prefix(&gtk4::Image::from_icon_name("utilities-terminal-symbolic"));
        let copy_cfg_btn = action_button("Copy client config", "flat", Some("edit-copy-symbolic"));
        cmd_row.add_suffix(&copy_cfg_btn);
        connect_g.add(&cmd_row);
        connect_g.add(&info_row(
            "Works with Model Context Protocol (MCP) clients",
            "Runs locally with your normal user permissions. Scripts can also use `asusius agent` with `--json`.",
            "dialog-information-symbolic",
        ));

        let ui = Rc::new(UiRefs {
            ctx,
            master_sw: master_sw.clone(),
            level_dd: level_dd.clone(),
            level_help_row,
            high_sw: high_sw.clone(),
            st_row,
            st_dur,
            st_btn: st_btn.clone(),
            pending_grp: pending_g.clone(),
            pending_empty,
            pending_rows: RefCell::new(Vec::new()),
            activity_list,
            activity_sw,
            activity_empty,
            watcher: RefCell::new(AgentStoreWatcher::from_defaults()),
            acc: RefCell::new(acc),
            poll_timer: RefCell::new(None),
            ticks: Cell::new(0),
            quiet: Cell::new(true),
        });

        // Wire master switch
        let ui_m = Rc::downgrade(&ui);
        master_sw.connect_active_notify(move |sw| {
            let Some(u) = ui_m.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = sw.is_active();
            let now = now_unix();
            let mut acc = AgentAccess::load_or_default(&access_path());
            if on && acc.error.is_some() {
                acc = AgentAccess::default();
            } else {
                acc.enabled = on;
                if !on {
                    acc.standing_grant = None;
                }
            }
            if let Err(e) = acc.save(&access_path()) {
                (u.ctx.toast)(&format!("Failed to save agent access: {e}"));
            } else {
                let _ = append_owner_audit(
                    &audit_path(),
                    "access",
                    if on { "grant" } else { "revoke" },
                    json!({ "enabled": on }),
                    json!({}),
                    now,
                );
                (u.ctx.toast)(if on {
                    "Agent access on"
                } else {
                    "Agent access off"
                });
            }
            refresh_store(&u, true);
        });

        // Wire access level ComboRow
        let ui_l = Rc::downgrade(&ui);
        level_dd.connect_selected_notify(move |dd| {
            let Some(u) = ui_l.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let lvl = PAGE_LEVELS
                .get(dd.selected() as usize)
                .copied()
                .unwrap_or(AccessLevel::Read);
            let now = now_unix();
            let mut acc = AgentAccess::load_or_default(&access_path());
            if acc.error.is_some() {
                acc = AgentAccess::default();
            }
            acc.enabled = true;
            acc.level = lvl;
            if lvl < AccessLevel::ControlBasic {
                acc.standing_grant = None;
            }
            acc.revoked_at = None;
            if let Err(e) = acc.save(&access_path()) {
                (u.ctx.toast)(&format!("Failed to save level: {e}"));
            } else {
                let _ = append_owner_audit(
                    &audit_path(),
                    "level",
                    "grant",
                    json!({ "level": lvl.as_str() }),
                    json!({}),
                    now,
                );
                (u.ctx.toast)(&format!("{} for agents", level_title(lvl)));
            }
            refresh_store(&u, true);
        });

        // Wire high-risk switch
        let ui_h = Rc::downgrade(&ui);
        high_sw.connect_active_notify(move |sw| {
            let Some(u) = ui_h.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = sw.is_active();
            let now = now_unix();
            let mut acc = AgentAccess::load_or_default(&access_path());
            acc.high_risk_tools = on;
            if let Err(e) = acc.save(&access_path()) {
                (u.ctx.toast)(&format!("Failed to save high-risk tools setting: {e}"));
            } else {
                let _ = append_owner_audit(
                    &audit_path(),
                    "high_risk_tools",
                    if on { "grant" } else { "revoke" },
                    json!({ "enabled": on }),
                    json!({}),
                    now,
                );
                (u.ctx.toast)(if on {
                    "High-risk tools on (approval per call)"
                } else {
                    "High-risk tools off"
                });
            }
            refresh_store(&u, true);
        });

        // Wire standing approval Allow / End now button
        let ui_st = Rc::downgrade(&ui);
        st_btn.connect_clicked(move |_| {
            let Some(u) = ui_st.upgrade() else { return };
            let now = now_unix();
            let mut acc = AgentAccess::load_or_default(&access_path());
            if acc.active_standing(now).is_some() {
                acc.standing_grant = None;
                if let Err(e) = acc.save(&access_path()) {
                    (u.ctx.toast)(&format!("Failed to end standing approval: {e}"));
                } else {
                    let _ = append_owner_audit(
                        &audit_path(),
                        "standing_grant",
                        "revoke",
                        json!({}),
                        json!({}),
                        now,
                    );
                    (u.ctx.toast)("Standing approval ended");
                }
            } else {
                let idx = u.st_dur.selected() as usize;
                let (title, secs) = DURATIONS.get(idx).copied().unwrap_or(DURATIONS[1]);
                let lvl = if acc.level == AccessLevel::ControlAll {
                    AccessLevel::ControlAll
                } else {
                    AccessLevel::ControlBasic
                };
                if let Err(e) = acc.grant_standing(lvl, secs, now) {
                    (u.ctx.toast)(&e.to_string());
                } else if let Err(e) = acc.save(&access_path()) {
                    (u.ctx.toast)(&format!("Failed to save standing approval: {e}"));
                } else {
                    let _ = append_owner_audit(
                        &audit_path(),
                        "standing_grant",
                        "grant",
                        json!({ "level": lvl.as_str(), "for_s": secs }),
                        json!({}),
                        now,
                    );
                    (u.ctx.toast)(&format!("Basic changes approved for {title}"));
                }
            }
            refresh_store(&u, true);
        });

        // Wire Revoke all kill switch
        let ui_rev = Rc::downgrade(&ui);
        revoke_btn.connect_clicked(move |_| {
            let Some(u) = ui_rev.upgrade() else { return };
            let now = now_unix();
            match revoke_all_and_cancel(&access_path(), &approvals_path(), &audit_path(), now) {
                Ok(_) => {
                    (u.ctx.toast)("All agent access revoked");
                }
                Err(e) => {
                    (u.ctx.toast)(&format!("Revoke failed: {e}"));
                }
            }
            refresh_store(&u, true);
        });

        // Wire Copy client config
        let toast_cp = Rc::clone(&ui.ctx.toast);
        copy_cfg_btn.connect_clicked(move |_| {
            let snippet = client_config_snippet();
            if let Some(disp) = gdk::Display::default() {
                disp.clipboard().set_text(&snippet);
                toast_cp("Client config copied");
            } else {
                toast_cp("Clipboard unavailable");
            }
        });

        ui.quiet.set(false);
        refresh_store(&ui, true);

        Self {
            root: prefs_scroll_page(&[&access_g, &pending_g, &standing_g, &activity_g, &connect_g]),
            ui,
        }
    }
}

impl Drop for AgentPage {
    fn drop(&mut self) {
        stop_poll(&self.ui);
    }
}

impl PageWidget for AgentPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ui.ticks.set(0);
        refresh_store(&self.ui, true);
        start_poll(&self.ui);
    }

    fn on_hidden(&mut self) {
        stop_poll(&self.ui);
    }
}

fn stop_poll(ui: &Rc<UiRefs>) {
    if let Some(id) = ui.poll_timer.borrow_mut().take() {
        id.remove();
    }
}

fn start_poll(ui: &Rc<UiRefs>) {
    stop_poll(ui);
    let ui_w = Rc::downgrade(ui);
    let id = glib::timeout_add_seconds_local(POLL_SECS, move || {
        let Some(u) = ui_w.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let next_tick = u.ticks.get().wrapping_add(1);
        u.ticks.set(next_tick);
        let force = next_tick.is_multiple_of(FORCE_EVERY_TICKS);
        refresh_store(&u, force);
        glib::ControlFlow::Continue
    });
    *ui.poll_timer.borrow_mut() = Some(id);
}

fn refresh_store(ui: &Rc<UiRefs>, force: bool) {
    let now = now_unix();
    let snap_opt = ui.watcher.borrow_mut().poll_if_changed(force, now);
    if let Some(snap) = snap_opt {
        apply_snapshot(ui, &snap, now);
    }
}

fn apply_snapshot(ui: &Rc<UiRefs>, snap: &AgentStoreSnapshot, now: f64) {
    *ui.acc.borrow_mut() = snap.access.clone();
    let acc = &snap.access;
    let on = acc.enabled && acc.error.is_none();

    ui.quiet.set(true);
    ui.master_sw.set_active(on);
    ui.master_sw.set_subtitle(&esc(&master_subtitle(acc, now)));

    let lvl_idx = PAGE_LEVELS
        .iter()
        .position(|&l| l == acc.level)
        .unwrap_or(0);
    let shown_lvl = PAGE_LEVELS[lvl_idx];
    ui.level_dd.set_selected(lvl_idx as u32);
    ui.level_dd
        .set_tooltip_text(Some(&format!("Access level: {}", level_title(shown_lvl))));
    ui.level_help_row.set_subtitle(&esc(level_help(shown_lvl)));
    ui.high_sw.set_active(acc.high_risk_tools);
    ui.quiet.set(false);

    ui.level_dd.set_sensitive(on);
    ui.high_sw
        .set_sensitive(on && acc.level == AccessLevel::ControlAll);

    let active_grant = acc.active_standing(now);
    ui.st_row.set_subtitle(&esc(&standing_text(acc, now)));
    ui.st_dur.set_visible(active_grant.is_none());
    ui.st_btn.set_label(if active_grant.is_some() {
        "End now"
    } else {
        "Allow"
    });
    if active_grant.is_some() {
        ui.st_btn.remove_css_class("suggested-action");
    } else {
        ui.st_btn.add_css_class("suggested-action");
    }
    ui.st_row.set_sensitive(on);

    // Pending approvals
    {
        let mut pr = ui.pending_rows.borrow_mut();
        clear_pref_group_rows(&ui.pending_grp, &mut pr);
    }
    ui.pending_empty.set_visible(snap.pending.is_empty());
    for entry in snap.pending.iter().take(10) {
        let high = entry.tier == "high";
        let title = if entry.summary.trim().is_empty() {
            entry.tool.as_str()
        } else {
            entry.summary.as_str()
        };

        let mut sub_bits = Vec::new();
        if !entry.client.trim().is_empty() {
            sub_bits.push(entry.client.trim().to_string());
        }
        let launcher = launcher_from_entry(entry);
        if !launcher.is_empty() {
            sub_bits.push(launcher);
        }
        let ago = ago_text(entry.created_at, now);
        if !ago.is_empty() {
            sub_bits.push(ago);
        }
        let mut subtitle = sub_bits.join(" · ");
        if !entry.reason.trim().is_empty() {
            if !subtitle.is_empty() {
                subtitle.push('\n');
            }
            subtitle.push_str(&format!(
                "Stated reason (unverified): “{}”",
                entry.reason.trim()
            ));
        }

        let r = adw::ActionRow::new();
        r.set_title(&esc(title));
        r.set_title_lines(0);
        r.set_subtitle(&esc(&subtitle));
        r.set_subtitle_lines(0);
        r.add_prefix(&gtk4::Image::from_icon_name(if high {
            "dialog-warning-symbolic"
        } else {
            "dialog-question-symbolic"
        }));

        if high {
            r.add_suffix(&pill_label("High risk", "warn"));
        }

        let deny_b = action_button("Deny", "flat", None);
        let ui_d = Rc::downgrade(ui);
        let entry_d = entry.clone();
        deny_b.connect_clicked(move |_| {
            if let Some(u) = ui_d.upgrade() {
                decide_and_audit(&u, &entry_d, false);
            }
        });

        let app_b = action_button("Approve once", "suggested-action", None);
        let ui_a = Rc::downgrade(ui);
        let entry_a = entry.clone();
        app_b.connect_clicked(move |_| {
            let Some(u) = ui_a.upgrade() else { return };
            if entry_a.tier == "high" {
                let params_json = serde_json::to_string_pretty(&entry_a.params)
                    .unwrap_or_else(|_| entry_a.params.to_string());
                let mut body = format!(
                    "{}\n\nExact values:\n{params_json}",
                    if entry_a.summary.is_empty() {
                        &entry_a.tool
                    } else {
                        &entry_a.summary
                    }
                );
                if !entry_a.client.is_empty() {
                    body.push_str(&format!("\n\nClient: {}", entry_a.client));
                }
                if !entry_a.reason.trim().is_empty() {
                    body.push_str(&format!(
                        "\nStated reason (unverified): “{}”",
                        entry_a.reason.trim()
                    ));
                }
                let ui_go = Rc::downgrade(&u);
                let ent_go = entry_a.clone();
                confirm_dialog(
                    &u.ctx.window,
                    "Approve a high-risk change?",
                    &body,
                    "Approve once",
                    true,
                    move || {
                        if let Some(u2) = ui_go.upgrade() {
                            decide_and_audit(&u2, &ent_go, true);
                        }
                    },
                );
            } else {
                decide_and_audit(&u, &entry_a, true);
            }
        });

        r.add_suffix(&deny_b);
        r.add_suffix(&app_b);
        let w: gtk4::Widget = r.upcast();
        ui.pending_grp.add(&w);
        ui.pending_rows.borrow_mut().push(w);
    }

    // Activity audit log (`recent_audit` already returns newest-first)
    clear_listbox(&ui.activity_list);
    let shown_audit: Vec<&Value> = snap.audit.iter().take(AUDIT_ROWS).collect();
    let has_audit = !shown_audit.is_empty();
    ui.activity_empty.set_visible(!has_audit);
    ui.activity_sw.set_visible(has_audit);
    ui.activity_sw
        .set_min_content_height((shown_audit.len().min(5) as i32) * ROW_PX);

    for item in shown_audit {
        let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("mcp");
        let dec = item.get("decision").and_then(|v| v.as_str()).unwrap_or("");
        let (badge_lbl, badge_tone) = decision_pill(dec);
        let who = item
            .get("client")
            .and_then(|v| v.as_str())
            .unwrap_or("client");
        let ts_txt = item
            .get("ts")
            .and_then(|v| v.as_f64())
            .map(fmt_local_hm)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                let t = item.get("time").and_then(|v| v.as_str()).unwrap_or("");
                if t.len() >= 16 {
                    t[11..16].to_string()
                } else {
                    t.to_string()
                }
            });

        let mut detail_bits = Vec::new();
        if let Some(res_obj) = item.get("result").and_then(|v| v.as_object()) {
            if let Some(s) = res_obj
                .get("summary")
                .or_else(|| res_obj.get("message"))
                .or_else(|| res_obj.get("detail"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                detail_bits.push(s.trim().to_string());
            } else if let Some(n) = res_obj.get("cancelled_pending").and_then(|v| v.as_u64()) {
                detail_bits.push(format!("{n} pending cancelled"));
            }
        }
        let launcher = process_label_from_val(item);
        if !launcher.is_empty() {
            detail_bits.push(launcher);
        }
        let sub = if detail_bits.is_empty() {
            who.to_string()
        } else {
            format!("{who} · {}", detail_bits.join(" · "))
        };

        let box_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        box_row.set_margin_top(8);
        box_row.set_margin_bottom(8);
        box_row.set_margin_start(12);
        box_row.set_margin_end(12);

        let time_lbl = gtk4::Label::new(Some(&ts_txt));
        time_lbl.add_css_class("numeric");
        time_lbl.add_css_class("dim-label");
        time_lbl.set_width_chars(5);
        time_lbl.set_valign(gtk4::Align::Center);
        box_row.append(&time_lbl);

        let mid = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        mid.set_hexpand(true);
        let what_lbl = gtk4::Label::new(Some(tool));
        what_lbl.set_xalign(0.0);
        what_lbl.set_ellipsize(pango::EllipsizeMode::End);
        what_lbl.set_tooltip_text(Some(tool));
        let sub_lbl = gtk4::Label::new(Some(&sub));
        sub_lbl.add_css_class("caption");
        sub_lbl.add_css_class("dim-label");
        sub_lbl.set_xalign(0.0);
        sub_lbl.set_ellipsize(pango::EllipsizeMode::End);
        sub_lbl.set_tooltip_text(Some(&sub));
        mid.append(&what_lbl);
        mid.append(&sub_lbl);
        box_row.append(&mid);

        box_row.append(&pill_label(badge_lbl, badge_tone));
        ui.activity_list.append(&box_row);
    }
}

fn decide_and_audit(ui: &Rc<UiRefs>, entry: &ApprovalEntry, approve: bool) {
    let now = now_unix();
    match decide_approval(&approvals_path(), &entry.id, approve, now) {
        Ok(decided) => {
            let _ = append_owner_audit(
                &audit_path(),
                &decided.tool,
                if approve { "approve" } else { "deny" },
                decided.params,
                json!({ "request_id": decided.id }),
                now,
            );
            (ui.ctx.toast)(if approve {
                "Approved once: the agent can now apply it"
            } else {
                "Request denied"
            });
        }
        Err(e) => {
            (ui.ctx.toast)(&e.to_string());
        }
    }
    refresh_store(ui, true);
}
