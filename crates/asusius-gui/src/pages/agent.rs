// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Agent Access page: MCP permissions, standing grants, live Pending Approvals, audit log.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use asusius_core::mcp::{
    access_path, approvals_path, audit_path, decide_approval, AccessLevel, AgentAccess,
    AgentStoreWatcher, StandingGrant,
};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    action_button, clear_pref_group_rows, esc, pill_label, prefs_scroll_page, set_pill_tone,
    PageContext,
};
use crate::shell::PageWidget;

fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub struct AgentPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    enable_sw: adw::SwitchRow,
    level_dd: adw::ComboRow,
    high_sw: adw::SwitchRow,
    standing_pill: gtk4::Label,
    pending_grp: adw::PreferencesGroup,
    pending_rows: Rc<RefCell<Vec<gtk4::Widget>>>,
    audit_grp: adw::PreferencesGroup,
    audit_rows: Rc<RefCell<Vec<gtk4::Widget>>>,
    watcher: Rc<RefCell<AgentStoreWatcher>>,
    poll_timer: Rc<RefCell<Option<glib::SourceId>>>,
    quiet: Rc<Cell<bool>>,
}

impl AgentPage {
    pub fn new(ctx: PageContext) -> Self {
        let quiet = Rc::new(Cell::new(true));
        let watcher = Rc::new(RefCell::new(AgentStoreWatcher::from_defaults()));
        let poll_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let pending_rows: Rc<RefCell<Vec<gtk4::Widget>>> = Rc::new(RefCell::new(Vec::new()));
        let audit_rows: Rc<RefCell<Vec<gtk4::Widget>>> = Rc::new(RefCell::new(Vec::new()));

        let g_perm = adw::PreferencesGroup::new();
        g_perm.set_title("MCP Agent Permissions (io.github.hamza-gouda1/asusius)");
        g_perm.set_description(Some(
            "Controls which hardware tools AI assistants can invoke via stdio MCP.",
        ));

        let acc = AgentAccess::load_or_default(&access_path());

        let enable_sw = adw::SwitchRow::new();
        enable_sw.set_title("Enable MCP Tool Access");
        enable_sw.set_active(acc.enabled);
        g_perm.add(&enable_sw);

        let level_dd = adw::ComboRow::new();
        level_dd.set_title("Access Level");
        level_dd.set_model(Some(&gtk4::StringList::new(&[
            "None (blocked)",
            "Read-only telemetry & capabilities",
            "Basic writes (profile, limits, RGB)",
            "All tools (high-impact unlocked if enabled below)",
        ])));
        level_dd.set_selected(match acc.level {
            AccessLevel::None => 0,
            AccessLevel::Read => 1,
            AccessLevel::ControlBasic => 2,
            AccessLevel::ControlAll => 3,
        });
        g_perm.add(&level_dd);

        let high_sw = adw::SwitchRow::new();
        high_sw.set_title("Allow High-Impact Changes Without Interactive Prompt");
        high_sw.set_subtitle("Applies to GPU mode, charge limit, and restore_defaults under All");
        high_sw.set_active(acc.high_risk_tools);
        g_perm.add(&high_sw);

        let grant_row = adw::ActionRow::new();
        grant_row.set_title("Temporary Standing Grant");
        let standing_pill = pill_label("None", "dim");
        grant_row.add_suffix(&standing_pill);
        g_perm.add(&grant_row);

        let grant_box = gtk4::FlowBox::new();
        grant_box.set_selection_mode(gtk4::SelectionMode::None);
        grant_box.set_min_children_per_line(1);
        grant_box.set_max_children_per_line(4);
        grant_box.set_column_spacing(6);
        grant_box.set_row_spacing(6);
        grant_box.set_margin_top(6);
        grant_box.set_margin_bottom(6);
        for (lbl, secs) in [("15m", 900.0), ("1h", 3600.0), ("4h", 14400.0)] {
            let b = action_button(lbl, "", None);
            let q = Rc::clone(&quiet);
            b.connect_clicked(glib::clone!(
                #[weak]
                standing_pill,
                move |_| {
                    if q.get() {
                        return;
                    }
                    let mut cur = AgentAccess::load_or_default(&access_path());
                    let now = now_unix();
                    cur.standing_grant = Some(StandingGrant {
                        level: AccessLevel::ControlBasic,
                        granted_at: now,
                        expires_at: now + secs,
                    });
                    let _ = cur.save(&access_path());
                    set_pill_tone(&standing_pill, &format!("Basic ({lbl})"), "ok");
                }
            ));
            grant_box.insert(&b, -1);
        }
        let revoke_btn = action_button("Revoke All", "destructive-action", None);
        revoke_btn.connect_clicked(glib::clone!(
            #[weak]
            standing_pill,
            move |_| {
                let mut cur = AgentAccess::load_or_default(&access_path());
                cur.standing_grant = None;
                cur.enabled = false;
                cur.level = AccessLevel::None;
                cur.high_risk_tools = false;
                let _ = cur.save(&access_path());
                set_pill_tone(&standing_pill, "Revoked", "dim");
            }
        ));
        grant_box.insert(&revoke_btn, -1);
        g_perm.add(&grant_box);

        let q_sp = Rc::clone(&quiet);
        let save_policy: Rc<dyn Fn()> = Rc::new(glib::clone!(
            #[weak]
            enable_sw,
            #[weak]
            level_dd,
            #[weak]
            high_sw,
            move || {
                if q_sp.get() {
                    return;
                }
                let mut cur = AgentAccess::load_or_default(&access_path());
                cur.enabled = enable_sw.is_active();
                cur.level = match level_dd.selected() {
                    1 => AccessLevel::Read,
                    2 => AccessLevel::ControlBasic,
                    3 => AccessLevel::ControlAll,
                    _ => AccessLevel::None,
                };
                cur.high_risk_tools = high_sw.is_active();
                let _ = cur.save(&access_path());
            }
        ));
        let sp1 = Rc::clone(&save_policy);
        enable_sw.connect_active_notify(move |_| sp1());
        let sp2 = Rc::clone(&save_policy);
        level_dd.connect_selected_notify(move |_| sp2());
        let sp3 = Rc::clone(&save_policy);
        high_sw.connect_active_notify(move |_| sp3());

        let pending_grp = adw::PreferencesGroup::new();
        pending_grp.set_title("Pending Agent Approvals");
        pending_grp.set_description(Some(
            "Approve or deny high-impact operations queued by MCP clients.",
        ));

        let audit_grp = adw::PreferencesGroup::new();
        audit_grp.set_title("Recent MCP Audit Log");

        quiet.set(false);
        Self {
            root: prefs_scroll_page(&[&g_perm, &pending_grp, &audit_grp]),
            ctx,
            enable_sw,
            level_dd,
            high_sw,
            standing_pill,
            pending_grp,
            pending_rows,
            audit_grp,
            audit_rows,
            watcher,
            poll_timer,
            quiet,
        }
    }

    fn stop_poll(&self) {
        if let Some(id) = self.poll_timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn refresh_store(&self, force: bool) {
        let now = now_unix();
        let Some(snap) = self.watcher.borrow_mut().poll_if_changed(force, now) else {
            return;
        };

        self.quiet.set(true);
        self.enable_sw.set_active(snap.access.enabled);
        self.level_dd.set_selected(match snap.access.level {
            AccessLevel::None => 0,
            AccessLevel::Read => 1,
            AccessLevel::ControlBasic => 2,
            AccessLevel::ControlAll => 3,
        });
        self.high_sw.set_active(snap.access.high_risk_tools);
        if let Some(ref g) = snap.access.standing_grant {
            if now >= g.granted_at && now < g.expires_at {
                let mins = ((g.expires_at - now) / 60.0).ceil().max(1.0) as u64;
                set_pill_tone(
                    &self.standing_pill,
                    &format!("{} ({mins}m)", g.level.as_str()),
                    "ok",
                );
            } else {
                set_pill_tone(&self.standing_pill, "Expired", "dim");
            }
        } else {
            set_pill_tone(&self.standing_pill, "None", "dim");
        }
        self.quiet.set(false);

        {
            let mut pr = self.pending_rows.borrow_mut();
            clear_pref_group_rows(&self.pending_grp, &mut pr);
            if snap.pending.is_empty() {
                let r = adw::ActionRow::new();
                r.set_title("No pending approval requests");
                let w: gtk4::Widget = r.upcast();
                self.pending_grp.add(&w);
                pr.push(w);
            } else {
                for entry in snap.pending.iter().take(10) {
                    let r = adw::ActionRow::new();
                    r.set_title(&esc(&entry.tool));
                    r.set_subtitle(&esc(&entry.summary));
                    let app_b = action_button("Approve", "suggested-action", None);
                    let deny_b = action_button("Deny", "destructive-action", None);

                    let id_a = entry.id.clone();
                    let t_a = Rc::clone(&self.ctx.toast);
                    app_b.connect_clicked(glib::clone!(
                        #[weak]
                        r,
                        move |_| {
                            if let Err(e) =
                                decide_approval(&approvals_path(), &id_a, true, now_unix())
                            {
                                t_a(&e.to_string());
                            } else {
                                r.set_visible(false);
                                t_a("Request approved");
                            }
                        }
                    ));

                    let id_d = entry.id.clone();
                    let t_d = Rc::clone(&self.ctx.toast);
                    deny_b.connect_clicked(glib::clone!(
                        #[weak]
                        r,
                        move |_| {
                            if let Err(e) =
                                decide_approval(&approvals_path(), &id_d, false, now_unix())
                            {
                                t_d(&e.to_string());
                            } else {
                                r.set_visible(false);
                                t_d("Request denied");
                            }
                        }
                    ));

                    r.add_suffix(&app_b);
                    r.add_suffix(&deny_b);
                    let w: gtk4::Widget = r.upcast();
                    self.pending_grp.add(&w);
                    pr.push(w);
                }
            }
        }

        {
            let mut ar = self.audit_rows.borrow_mut();
            clear_pref_group_rows(&self.audit_grp, &mut ar);
            let _ = &audit_path;
            for item in snap.audit.iter().rev().take(20) {
                let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("mcp");
                let allowed = item
                    .get("allowed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let note = item.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                let r = adw::ActionRow::new();
                r.set_title(&esc(tool));
                if !note.is_empty() {
                    r.set_subtitle(&esc(note));
                }
                r.add_suffix(&pill_label(
                    if allowed { "Allowed" } else { "Blocked" },
                    if allowed { "ok" } else { "err" },
                ));
                let w: gtk4::Widget = r.upcast();
                self.audit_grp.add(&w);
                ar.push(w);
            }
        }
    }
}

impl Drop for AgentPage {
    fn drop(&mut self) {
        self.stop_poll();
    }
}

impl PageWidget for AgentPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.refresh_store(true);
        self.stop_poll();
        let watcher = Rc::clone(&self.watcher);
        let pending_grp = self.pending_grp.clone();
        let pending_rows = Rc::clone(&self.pending_rows);
        let audit_grp = self.audit_grp.clone();
        let audit_rows = Rc::clone(&self.audit_rows);
        let ctx_c = self.ctx.clone();
        let id = glib::timeout_add_seconds_local(
            1,
            glib::clone!(
                #[weak]
                pending_grp,
                #[weak]
                audit_grp,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    let now = now_unix();
                    if let Some(snap) = watcher.borrow_mut().poll_if_changed(false, now) {
                        let mut pr = pending_rows.borrow_mut();
                        clear_pref_group_rows(&pending_grp, &mut pr);
                        for entry in snap.pending.iter().take(10) {
                            let r = adw::ActionRow::new();
                            r.set_title(&esc(&entry.tool));
                            r.set_subtitle(&esc(&entry.summary));
                            let app_b = action_button("Approve", "suggested-action", None);
                            let id_a = entry.id.clone();
                            let t_a = Rc::clone(&ctx_c.toast);
                            app_b.connect_clicked(glib::clone!(
                                #[weak]
                                r,
                                move |_| {
                                    if let Err(e) =
                                        decide_approval(&approvals_path(), &id_a, true, now_unix())
                                    {
                                        t_a(&e.to_string());
                                    } else {
                                        r.set_visible(false);
                                    }
                                }
                            ));
                            r.add_suffix(&app_b);
                            let w: gtk4::Widget = r.upcast();
                            pending_grp.add(&w);
                            pr.push(w);
                        }

                        let mut ar = audit_rows.borrow_mut();
                        clear_pref_group_rows(&audit_grp, &mut ar);
                        for item in snap.audit.iter().rev().take(20) {
                            let tool = item.get("tool").and_then(|v| v.as_str()).unwrap_or("mcp");
                            let r = adw::ActionRow::new();
                            r.set_title(&esc(tool));
                            let w: gtk4::Widget = r.upcast();
                            audit_grp.add(&w);
                            ar.push(w);
                        }
                    }
                    glib::ControlFlow::Continue
                }
            ),
        );
        *self.poll_timer.borrow_mut() = Some(id);
    }

    fn on_hidden(&mut self) {
        self.stop_poll();
    }
}
