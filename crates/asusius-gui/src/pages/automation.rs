// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Automation page: asusiusd user service controls, rule list & editor, presets, activity log.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_core::config::AppConfig;
use asusius_sys::services::ServiceAction;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use serde_json::{json, Value};

use crate::pages::{
    action_button, clear_pref_group_rows, esc, pill_label, prefs_scroll_page, set_pill_tone,
    PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationRuleSummary {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub trigger: String,
    pub priority: i64,
}

pub fn summarize_rule(v: &Value) -> AutomationRuleSummary {
    let id = v
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or("rule")
        .to_string();
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or(&id)
        .to_string();
    let enabled = v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true);
    let trigger = v
        .get("trigger")
        .and_then(|t| {
            t.get("type")
                .or_else(|| t.get("kind"))
                .and_then(|x| x.as_str())
        })
        .unwrap_or("manual")
        .to_string();
    let priority = v.get("priority").and_then(|x| x.as_i64()).unwrap_or(0);
    AutomationRuleSummary {
        id,
        name,
        enabled,
        trigger,
        priority,
    }
}

pub fn preset_rule_suggestions() -> Vec<Value> {
    vec![
        json!({
            "id": "ac_performance",
            "name": "Boost on AC Power",
            "enabled": true,
            "priority": 10,
            "trigger": { "type": "ac_online", "value": true },
            "actions": [{ "type": "profile", "value": "performance" }]
        }),
        json!({
            "id": "bat_quiet",
            "name": "Quiet on Battery",
            "enabled": true,
            "priority": 10,
            "trigger": { "type": "on_battery", "value": true },
            "actions": [{ "type": "profile", "value": "quiet" }]
        }),
        json!({
            "id": "night_dim",
            "name": "Dim Backlight at Night",
            "enabled": true,
            "priority": 5,
            "trigger": { "type": "time_window", "start": "22:00", "end": "07:00" },
            "actions": [{ "type": "kbd_brightness", "value": 1 }]
        }),
    ]
}

pub struct AutomationPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    svc_row: adw::ActionRow,
    svc_pill: gtk4::Label,
    svc_toggle_btn: gtk4::Button,
    svc_running: Rc<Cell<bool>>,
    enabled_sw: adw::SwitchRow,
    dry_sw: adw::SwitchRow,
    quiet: Rc<Cell<bool>>,
    cfg: Rc<RefCell<AppConfig>>,
    rules_grp: adw::PreferencesGroup,
    rule_rows: Vec<gtk4::Widget>,
    activity_grp: adw::PreferencesGroup,
    act_rows: Vec<gtk4::Widget>,
}

impl AutomationPage {
    pub fn new(ctx: PageContext) -> Self {
        let cfg = Rc::new(RefCell::new(
            AppConfig::load(Some(&asusius_core::config::config_path())).unwrap_or_default(),
        ));
        let quiet = Rc::new(Cell::new(true));
        let svc_running = Rc::new(Cell::new(false));

        // 1. Service card
        let g_svc = adw::PreferencesGroup::new();
        g_svc.set_title("asusiusd Service");
        g_svc.set_description(Some(
            "User systemd daemon enforcing automation rules, Smart Game Mode, and 60 Hz RGB effects.",
        ));
        let reload_btn = action_button("Reload Config", "", Some("view-refresh-symbolic"));
        let hub_rl = Rc::clone(&ctx.hub);
        reload_btn.connect_clicked(move |_| hub_rl.send(GuiCommand::ReloadDaemon));
        g_svc.set_header_suffix(Some(&reload_btn));

        let svc_row = adw::ActionRow::new();
        svc_row.set_title("asusiusd.service");
        svc_row.set_subtitle("Checking status…");
        let svc_pill = pill_label("Stopped", "dim");
        let svc_toggle_btn = action_button("Start", "suggested-action", None);
        let sr_c = Rc::clone(&svc_running);
        let hub_t = Rc::clone(&ctx.hub);
        svc_toggle_btn.connect_clicked(move |_| {
            let act = if sr_c.get() {
                ServiceAction::Stop
            } else {
                ServiceAction::Start
            };
            hub_t.send(GuiCommand::ControlAsusiusd(act));
        });
        svc_row.add_suffix(&svc_pill);
        svc_row.add_suffix(&svc_toggle_btn);
        g_svc.add(&svc_row);

        let enabled_sw = adw::SwitchRow::new();
        enabled_sw.set_title("Run automation rules");
        enabled_sw.set_active(cfg.borrow().automation.enabled);
        let dry_sw = adw::SwitchRow::new();
        dry_sw.set_title("Dry run mode");
        dry_sw.set_subtitle("Log matching triggers without changing hardware state");
        dry_sw.set_active(cfg.borrow().automation.dry_run);

        let cfg1 = Rc::clone(&cfg);
        let q1 = Rc::clone(&quiet);
        let hub1 = Rc::clone(&ctx.hub);
        enabled_sw.connect_active_notify(move |s| {
            if q1.get() {
                return;
            }
            let mut c = cfg1.borrow().clone();
            c.automation.enabled = s.is_active();
            *cfg1.borrow_mut() = c.clone();
            hub1.send(GuiCommand::SaveAppConfig {
                config: c,
                reload_daemon: true,
            });
        });

        let cfg2 = Rc::clone(&cfg);
        let q2 = Rc::clone(&quiet);
        let hub2 = Rc::clone(&ctx.hub);
        dry_sw.connect_active_notify(move |s| {
            if q2.get() {
                return;
            }
            let mut c = cfg2.borrow().clone();
            c.automation.dry_run = s.is_active();
            *cfg2.borrow_mut() = c.clone();
            hub2.send(GuiCommand::SaveAppConfig {
                config: c,
                reload_daemon: true,
            });
        });
        g_svc.add(&enabled_sw);
        g_svc.add(&dry_sw);

        // 2. Rules group + Add dialog
        let rules_grp = adw::PreferencesGroup::new();
        rules_grp.set_title("Configured Rules");
        let add_btn = action_button("Add Rule", "", Some("list-add-symbolic"));
        rules_grp.set_header_suffix(Some(&add_btn));

        let sugg_grp = adw::PreferencesGroup::new();
        sugg_grp.set_title("Quick Rule Presets");
        for preset in preset_rule_suggestions() {
            let sum = summarize_rule(&preset);
            let r = adw::ActionRow::new();
            r.set_title(&esc(&sum.name));
            r.set_subtitle(&esc(&format!(
                "Trigger: {} · Priority {}",
                sum.trigger, sum.priority
            )));
            let use_btn = action_button("Add Preset", "", None);
            let cfg_p = Rc::clone(&cfg);
            let hub_p = Rc::clone(&ctx.hub);
            use_btn.connect_clicked(move |_| {
                let mut c = cfg_p.borrow().clone();
                if !c
                    .automation
                    .rules
                    .iter()
                    .any(|x| summarize_rule(x).id == sum.id)
                {
                    c.automation.rules.push(preset.clone());
                    *cfg_p.borrow_mut() = c.clone();
                    hub_p.send(GuiCommand::SaveAppConfig {
                        config: c,
                        reload_daemon: true,
                    });
                }
            });
            r.add_suffix(&use_btn);
            sugg_grp.add(&r);
        }

        let activity_grp = adw::PreferencesGroup::new();
        activity_grp.set_title("Recent Daemon Activity");

        let ctx_add = ctx.clone();
        let cfg_add = Rc::clone(&cfg);
        add_btn.connect_clicked(move |_| show_add_rule_dialog(&ctx_add, &cfg_add));

        quiet.set(false);
        let mut page = Self {
            root: prefs_scroll_page(&[&g_svc, &rules_grp, &sugg_grp, &activity_grp]),
            ctx,
            svc_row,
            svc_pill,
            svc_toggle_btn,
            svc_running,
            enabled_sw,
            dry_sw,
            quiet,
            cfg,
            rules_grp,
            rule_rows: Vec::new(),
            activity_grp,
            act_rows: Vec::new(),
        };
        page.rebuild_rules();
        page
    }

    fn rebuild_rules(&mut self) {
        clear_pref_group_rows(&self.rules_grp, &mut self.rule_rows);
        let rules = self.cfg.borrow().automation.rules.clone();
        if rules.is_empty() {
            let r = adw::ActionRow::new();
            r.set_title("No automation rules configured");
            r.set_subtitle("Add a rule above or click a preset below.");
            let w: gtk4::Widget = r.upcast();
            self.rules_grp.add(&w);
            self.rule_rows.push(w);
            return;
        }
        for (idx, rv) in rules.iter().enumerate() {
            let s = summarize_rule(rv);
            let r = adw::ActionRow::new();
            r.set_title(&esc(&s.name));
            r.set_subtitle(&esc(&format!(
                "Trigger: {} · Priority {}",
                s.trigger, s.priority
            )));
            r.add_prefix(&pill_label(
                if s.enabled { "On" } else { "Off" },
                if s.enabled { "ok" } else { "dim" },
            ));
            let del = action_button("Delete", "destructive-action", Some("user-trash-symbolic"));
            let cfg_d = Rc::clone(&self.cfg);
            let hub_d = Rc::clone(&self.ctx.hub);
            del.connect_clicked(glib::clone!(
                #[weak]
                r,
                move |_| {
                    let mut c = cfg_d.borrow().clone();
                    if idx < c.automation.rules.len() {
                        c.automation.rules.remove(idx);
                        *cfg_d.borrow_mut() = c.clone();
                        r.set_visible(false);
                        hub_d.send(GuiCommand::SaveAppConfig {
                            config: c,
                            reload_daemon: true,
                        });
                    }
                }
            ));
            r.add_suffix(&del);
            let w: gtk4::Widget = r.upcast();
            self.rules_grp.add(&w);
            self.rule_rows.push(w);
        }
    }
}

fn show_add_rule_dialog(ctx: &PageContext, cfg_rc: &Rc<RefCell<AppConfig>>) {
    let dlg = adw::Dialog::builder()
        .title("New Automation Rule")
        .content_width(400)
        .content_height(320)
        .build();
    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    vbox.set_margin_top(16);
    vbox.set_margin_bottom(16);
    vbox.set_margin_start(16);
    vbox.set_margin_end(16);

    let grp = adw::PreferencesGroup::new();
    let name_entry = adw::EntryRow::new();
    name_entry.set_title("Rule Name");
    name_entry.set_text("Custom Rule");

    let trig_dd = adw::ComboRow::new();
    trig_dd.set_title("Trigger");
    trig_dd.set_model(Some(&gtk4::StringList::new(&[
        "ac_online",
        "on_battery",
        "time_window",
    ])));

    let prof_dd = adw::ComboRow::new();
    prof_dd.set_title("Target Profile");
    prof_dd.set_model(Some(&gtk4::StringList::new(&[
        "quiet",
        "balanced",
        "performance",
    ])));
    prof_dd.set_selected(2);

    grp.add(&name_entry);
    grp.add(&trig_dd);
    grp.add(&prof_dd);
    vbox.append(&grp);

    let save_b = action_button("Create Rule", "suggested-action", None);
    let c_rc = Rc::clone(cfg_rc);
    let hub = Rc::clone(&ctx.hub);
    let dlg_c = dlg.clone();
    save_b.connect_clicked(move |_| {
        let name = name_entry.text().to_string();
        let trig = match trig_dd.selected() {
            1 => "on_battery",
            2 => "time_window",
            _ => "ac_online",
        };
        let prof = match prof_dd.selected() {
            0 => "quiet",
            1 => "balanced",
            _ => "performance",
        };
        let id = format!(
            "rule_{}",
            name.to_ascii_lowercase()
                .chars()
                .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
                .collect::<String>()
        );
        let mut c = c_rc.borrow().clone();
        c.automation.rules.push(json!({
            "id": id,
            "name": if name.is_empty() { "Custom Rule" } else { &name },
            "enabled": true,
            "priority": 10,
            "trigger": { "type": trig },
            "actions": [{ "type": "profile", "value": prof }]
        }));
        *c_rc.borrow_mut() = c.clone();
        hub.send(GuiCommand::SaveAppConfig {
            config: c,
            reload_daemon: true,
        });
        dlg_c.close();
    });
    vbox.append(&save_b);
    dlg.set_child(Some(&vbox));
    dlg.present(Some(&ctx.window));
}

impl PageWidget for AutomationPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.quiet.set(true);
        let loaded =
            AppConfig::load(Some(&asusius_core::config::config_path())).unwrap_or_default();
        self.enabled_sw.set_active(loaded.automation.enabled);
        self.dry_sw.set_active(loaded.automation.dry_run);
        *self.cfg.borrow_mut() = loaded;
        self.quiet.set(false);
        self.rebuild_rules();
        self.ctx.hub.send(GuiCommand::FetchDaemonActivity);
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        self.svc_running.set(status.running);
        if status.running {
            set_pill_tone(&self.svc_pill, &format!("PID {}", status.pid), "ok");
            self.svc_toggle_btn.set_label("Stop");
            self.svc_row.set_subtitle(&esc(&format!(
                "v{} · NoNewPrivileges={} · GameMode={}",
                status.version, status.no_new_privs, status.game_mode_active
            )));
        } else {
            set_pill_tone(&self.svc_pill, "Stopped", "dim");
            self.svc_toggle_btn.set_label("Start");
            self.svc_row.set_subtitle("Service inactive");
        }
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::ActionOk(msg) if msg == "Configuration saved" => {
                self.rebuild_rules();
            }
            GuiEvent::DaemonActivityLoaded(lines) => {
                clear_pref_group_rows(&self.activity_grp, &mut self.act_rows);
                if lines.is_empty() {
                    let r = adw::ActionRow::new();
                    r.set_title("No recent activity recorded");
                    let w: gtk4::Widget = r.upcast();
                    self.activity_grp.add(&w);
                    self.act_rows.push(w);
                } else {
                    for line in lines.iter().take(20) {
                        let r = adw::ActionRow::new();
                        r.set_title(&esc(line));
                        let w: gtk4::Widget = r.upcast();
                        self.activity_grp.add(&w);
                        self.act_rows.push(w);
                    }
                }
            }
            _ => {}
        }
    }
}
