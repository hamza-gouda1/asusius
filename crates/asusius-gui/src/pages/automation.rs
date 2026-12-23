// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Automation page: asusiusd user service controls, canonical rules (6 trigger faces,
//! 7 multi-action composition, priority, debounce, restore, live validation, dry-run test,
//! stable-ID delete), active rule badges, Quick Presets, config error banner, and
//! structured Activity Log.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use asusius_core::automation::{
    evaluate_rules_preview, parse_rules_from_values, slugify_rule_id, AutomationRule, RuleAction,
    RuleTrigger, WorldState, DAYS, PPD_NAMES,
};
use asusius_core::config::{config_path, AppConfig, ConfigPatch};
use asusius_sys::services::ServiceAction;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use serde_json::{json, Value};

use crate::pages::{
    a11y_name, action_button, append_csv_token, clear_pref_group_rows, confirm_dialog, esc,
    info_row, open_app_picker_dialog, pill_label, prefs_scroll_page, rgb_from_rgba, rgba_from_rgb,
    set_pill_tone, PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{format_hex_rgb, parse_hex_color_rgb, SOFTWARE_EFFECTS};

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
            "id": "ac-performance",
            "name": "Boost on AC Power",
            "enabled": true,
            "priority": 50,
            "debounce_s": 2,
            "restore": true,
            "trigger": { "type": "power", "source": "ac" },
            "actions": [{ "type": "profile", "value": "performance" }]
        }),
        json!({
            "id": "unplugged-quiet",
            "name": "Unplugged: Quiet",
            "enabled": true,
            "priority": 50,
            "debounce_s": 2,
            "restore": true,
            "trigger": { "type": "power", "source": "battery" },
            "actions": [
                { "type": "profile", "value": "quiet" },
                { "type": "kbd_brightness", "value": 1 }
            ]
        }),
        json!({
            "id": "quiet-nights",
            "name": "Quiet nights",
            "enabled": true,
            "priority": 40,
            "debounce_s": 0,
            "restore": true,
            "trigger": {
                "type": "schedule",
                "days": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"],
                "start": "23:00",
                "end": "07:00"
            },
            "actions": [{ "type": "profile", "value": "quiet" }]
        }),
    ]
}

fn quick_presets() -> Vec<Value> {
    vec![
        json!({
            "name": "Games get Performance",
            "enabled": true,
            "priority": 80,
            "debounce_s": 3,
            "restore": true,
            "trigger": { "type": "app", "names": ["steam", "gamescope", "lutris", "heroic"] },
            "actions": [
                { "type": "profile", "value": "performance" },
                { "type": "panel_overdrive", "value": true }
            ]
        }),
        json!({
            "name": "Unplugged: Quiet",
            "enabled": true,
            "priority": 50,
            "debounce_s": 2,
            "restore": true,
            "trigger": { "type": "power", "source": "battery" },
            "actions": [
                { "type": "profile", "value": "quiet" },
                { "type": "kbd_brightness", "value": 1 }
            ]
        }),
        json!({
            "name": "Low battery",
            "enabled": true,
            "priority": 90,
            "debounce_s": 0,
            "restore": true,
            "trigger": { "type": "battery", "below": 20, "hysteresis": 3 },
            "actions": [
                { "type": "profile", "value": "quiet" },
                { "type": "kbd_brightness", "value": 0 }
            ]
        }),
        json!({
            "name": "Quiet nights",
            "enabled": true,
            "priority": 40,
            "debounce_s": 0,
            "restore": true,
            "trigger": {
                "type": "schedule",
                "days": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"],
                "start": "23:00",
                "end": "07:00"
            },
            "actions": [{ "type": "profile", "value": "quiet" }]
        }),
    ]
}

const TRIGGERS: [(&str, &str, &str); 6] = [
    ("power-ac", "Plugged in", "ac-adapter-symbolic"),
    ("power-battery", "On battery", "battery-level-50-symbolic"),
    ("battery", "Battery level", "battery-level-20-symbolic"),
    ("app", "App is running", "view-app-grid-symbolic"),
    ("schedule", "Schedule", "alarm-symbolic"),
    (
        "profile",
        "Profile changes to",
        "power-profile-balanced-symbolic",
    ),
];

const PROFILES: [&str; 3] = ["quiet", "balanced", "performance"];
const BACKLIGHT_LABELS: [&str; 4] = ["Off", "Low", "Medium", "High"];

const ACTION_SPECS: [(&str, &str, &str); 8] = [
    (
        "profile",
        "Power profile",
        "Platform profile through the Controller",
    ),
    ("kbd_colour", "Keyboard colour", "Static colour"),
    ("kbd_brightness", "Keyboard backlight", "Brightness level"),
    ("charge_limit", "Charge limit", "Stop charging at"),
    (
        "panel_overdrive",
        "Panel overdrive",
        "Faster pixel response",
    ),
    ("refresh_rate", "Refresh rate", "Built-in display rate (Hz)"),
    ("ppd", "power-profiles-daemon", "GNOME's power mode"),
    ("effect", "Software effect", "Runs in asusiusd"),
];

fn trigger_face_key(trig: &RuleTrigger) -> &'static str {
    match trig {
        RuleTrigger::Power { source } => {
            if source == "battery" {
                "power-battery"
            } else {
                "power-ac"
            }
        }
        RuleTrigger::Battery { .. } => "battery",
        RuleTrigger::App { .. } => "app",
        RuleTrigger::Schedule { .. } => "schedule",
        RuleTrigger::Profile { .. } => "profile",
    }
}

fn trigger_icon(trig: &RuleTrigger) -> &'static str {
    let key = trigger_face_key(trig);
    TRIGGERS
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, _, ico)| *ico)
        .unwrap_or("media-playlist-repeat-symbolic")
}

fn unique_rule_id(base: &str, taken: &BTreeSet<String>) -> String {
    let s = slugify_rule_id(base);
    if !taken.contains(&s) {
        return s;
    }
    let mut i = 2u32;
    loop {
        let cand = format!("{s}-{i}");
        if !taken.contains(&cand) {
            return cand;
        }
        i += 1;
    }
}

struct RuleRowHandle {
    rule_id: String,
    badge: gtk4::Label,
}

struct DryRunTarget {
    test_g: glib::WeakRef<adw::PreferencesGroup>,
    test_btn: glib::WeakRef<gtk4::Button>,
    test_rows: Rc<RefCell<Vec<gtk4::Widget>>>,
}

struct UiRefs {
    ctx: PageContext,
    svc_banner: adw::Banner,
    svc_row: adw::ActionRow,
    svc_pill: gtk4::Label,
    svc_btn: gtk4::Button,
    svc_running: Cell<bool>,
    enabled_sw: adw::SwitchRow,
    dry_sw: adw::SwitchRow,
    dry_run_btn: gtk4::Button,
    cfg_err: adw::ActionRow,
    rules_grp: adw::PreferencesGroup,
    empty_row: adw::ActionRow,
    rule_rows: RefCell<Vec<gtk4::Widget>>,
    rule_handles: RefCell<Vec<RuleRowHandle>>,
    sugg_grp: adw::PreferencesGroup,
    sugg_rows: RefCell<Vec<gtk4::Widget>>,
    activity_grp: adw::PreferencesGroup,
    act_empty: adw::ActionRow,
    act_rows: RefCell<Vec<gtk4::Widget>>,
    dry_target: RefCell<Option<DryRunTarget>>,
    page_dry_rows: RefCell<Vec<gtk4::Widget>>,
    active_rule_ids: RefCell<BTreeSet<String>>,
    cfg: RefCell<AppConfig>,
    rules: RefCell<Vec<AutomationRule>>,
    quiet: Cell<bool>,
}

pub struct AutomationPage {
    root: gtk4::Box,
    ui: Rc<UiRefs>,
}

impl AutomationPage {
    pub fn new(ctx: PageContext) -> Self {
        let (cfg, cfg_load_err) = match AppConfig::load(Some(&config_path())) {
            Ok(c) => (c, None),
            Err(e) => (AppConfig::default(), Some(e.to_string())),
        };
        let (parsed_rules, parse_err) = match parse_rules_from_values(&cfg.automation.rules) {
            Ok(r) => (r, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        let initial_err = cfg_load_err.or(parse_err);

        let svc_banner = adw::Banner::new(
            "Background service is stopped. Rules and software lighting effects are paused.",
        );
        svc_banner.set_button_label(Some("Start service"));
        svc_banner.set_revealed(false);
        let hub_banner = Rc::clone(&ctx.hub);
        svc_banner.connect_button_clicked(move |_| {
            hub_banner.send(GuiCommand::ControlAsusiusd(ServiceAction::Start));
        });

        // 1. Service group
        let g_svc = adw::PreferencesGroup::new();
        g_svc.set_title("Service");
        g_svc.set_description(Some(
            "Background service runs your rules and software keyboard effects without elevated permissions.",
        ));
        let reload_btn = action_button(
            "Reload configuration",
            "flat",
            Some("view-refresh-symbolic"),
        );
        let svc_menu_pop = gtk4::Popover::new();
        let pop_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        pop_box.set_margin_top(4);
        pop_box.set_margin_bottom(4);
        pop_box.set_margin_start(4);
        pop_box.set_margin_end(4);
        pop_box.append(&reload_btn);
        svc_menu_pop.set_child(Some(&pop_box));
        let hub_rl = Rc::clone(&ctx.hub);
        let pop_close = svc_menu_pop.downgrade();
        reload_btn.connect_clicked(move |_| {
            if let Some(p) = pop_close.upgrade() {
                p.popdown();
            }
            hub_rl.send(GuiCommand::ReloadDaemon);
        });
        let svc_menu = gtk4::MenuButton::new();
        svc_menu.set_icon_name("view-more-symbolic");
        svc_menu.add_css_class("flat");
        svc_menu.set_valign(gtk4::Align::Center);
        svc_menu.set_popover(Some(&svc_menu_pop));
        svc_menu.set_tooltip_text(Some("Service options"));
        a11y_name(&svc_menu, "Service options");
        g_svc.set_header_suffix(Some(&svc_menu));

        let svc_row = adw::ActionRow::new();
        svc_row.set_title("asusiusd");
        svc_row.set_subtitle("Checking…");
        svc_row.add_prefix(&gtk4::Image::from_icon_name("system-run-symbolic"));
        let svc_pill = pill_label("Stopped", "dim");
        let svc_btn = action_button("Start", "suggested-action", None);
        svc_row.add_suffix(&svc_pill);
        svc_row.add_suffix(&svc_btn);
        g_svc.add(&svc_row);

        let enabled_sw = adw::SwitchRow::new();
        enabled_sw.set_title("Run rules");
        enabled_sw
            .set_subtitle("Saved preference · rules pause while the background service is stopped");
        enabled_sw.set_active(cfg.automation.enabled);
        g_svc.add(&enabled_sw);

        let dry_sw = adw::SwitchRow::new();
        dry_sw.set_title("Simulate changes");
        dry_sw.set_subtitle("Preview what rules would do without changing hardware settings");
        dry_sw.set_active(cfg.automation.dry_run);
        g_svc.add(&dry_sw);

        let dry_run_row = adw::ActionRow::new();
        dry_run_row.set_title("Test rules now");
        dry_run_row.set_subtitle("Evaluate all enabled rules right now without changing hardware");
        dry_run_row.add_prefix(&gtk4::Image::from_icon_name("system-run-symbolic"));
        let dry_run_btn = action_button("Test", "", None);
        dry_run_row.add_suffix(&dry_run_btn);
        g_svc.add(&dry_run_row);

        let cfg_err = info_row("Config file has an error", "", "dialog-warning-symbolic");
        if let Some(ref e) = initial_err {
            cfg_err.set_subtitle(&esc(e));
            cfg_err.set_visible(true);
        } else {
            cfg_err.set_visible(false);
        }
        g_svc.add(&cfg_err);

        let sim_exp = adw::ExpanderRow::new();
        sim_exp.set_title(&esc("Interactive rule simulator"));
        sim_exp.set_subtitle(&esc(
            "Test conditions offline to inspect matching rules, conflicts, and restoration",
        ));
        sim_exp.set_expanded(false);

        let sim_pwr = adw::ComboRow::new();
        sim_pwr.set_title("Power source");
        sim_pwr.set_model(Some(&gtk4::StringList::new(&["AC power", "Battery"])));

        let sim_bat = adw::SpinRow::with_range(0.0, 100.0, 1.0);
        sim_bat.set_title("Battery level (%)");
        sim_bat.set_value(75.0);

        let sim_apps = adw::EntryRow::new();
        sim_apps.set_title("Running apps (comma-separated)");
        let sim_pick = action_button("Pick…", "flat", Some("list-add-symbolic"));
        sim_pick.set_valign(gtk4::Align::Center);
        a11y_name(&sim_pick, "Pick running or installed app for simulator");
        {
            let ctx_sp = ctx.clone();
            let sa = sim_apps.downgrade();
            sim_pick.connect_clicked(move |_| {
                let sa2 = sa.clone();
                open_app_picker_dialog(&ctx_sp, "Pick app to simulate", move |tok| {
                    if let Some(e) = sa2.upgrade() {
                        e.set_text(&append_csv_token(&e.text(), &tok));
                    }
                });
            });
        }
        sim_apps.add_suffix(&sim_pick);

        let sim_day = adw::ComboRow::new();
        sim_day.set_title("Day of week");
        sim_day.set_model(Some(&gtk4::StringList::new(&[
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ])));

        let sim_time = adw::EntryRow::new();
        sim_time.set_title("Local time (HH:MM)");
        sim_time.set_text("20:00");

        let sim_prof = adw::ComboRow::new();
        sim_prof.set_title("Active profile");
        sim_prof.set_model(Some(&gtk4::StringList::new(&[
            "Quiet",
            "Balanced",
            "Performance",
        ])));
        sim_prof.set_selected(1);

        let sim_run_row = adw::ActionRow::new();
        sim_run_row.set_title(&esc("Evaluate conditions"));
        sim_run_row.set_subtitle(&esc(
            "Uses the same rule evaluator as the background service without touching hardware",
        ));
        let sim_btn = action_button("Simulate", "suggested-action", None);
        sim_btn.set_valign(gtk4::Align::Center);
        sim_run_row.add_suffix(&sim_btn);

        for row in [
            sim_pwr.upcast_ref::<gtk4::Widget>(),
            sim_bat.upcast_ref::<gtk4::Widget>(),
            sim_apps.upcast_ref::<gtk4::Widget>(),
            sim_day.upcast_ref::<gtk4::Widget>(),
            sim_time.upcast_ref::<gtk4::Widget>(),
            sim_prof.upcast_ref::<gtk4::Widget>(),
            sim_run_row.upcast_ref::<gtk4::Widget>(),
        ] {
            sim_exp.add_row(row);
        }
        g_svc.add(&sim_exp);

        // 2. Rules group
        let rules_grp = adw::PreferencesGroup::new();
        rules_grp.set_title("Rules");
        rules_grp.set_description(Some(
            "When a trigger starts its actions apply; when it ends the previous values return. Higher priority wins.",
        ));
        let add_btn = action_button("Add rule", "flat", Some("list-add-symbolic"));
        rules_grp.set_header_suffix(Some(&add_btn));

        let empty_row = info_row(
            "Create your first rule",
            "Start from a blank rule or pick a suggestion below.",
            "media-playlist-repeat-symbolic",
        );
        let create_empty_btn = action_button("Create rule", "suggested-action", None);
        empty_row.add_suffix(&create_empty_btn);
        rules_grp.add(&empty_row);

        // 3. Quick Presets (Suggestions) group
        let sugg_grp = adw::PreferencesGroup::new();
        sugg_grp.set_title("Suggestions");

        // 4. Activity group
        let activity_grp = adw::PreferencesGroup::new();
        activity_grp.set_title("Recent activity");
        activity_grp.set_description(Some("What the service did, newest first."));
        let act_empty = info_row(
            "Nothing yet",
            "Start the service to run rules.",
            "document-open-recent-symbolic",
        );
        activity_grp.add(&act_empty);

        let ui = Rc::new(UiRefs {
            ctx,
            svc_banner: svc_banner.clone(),
            svc_row,
            svc_pill,
            svc_btn: svc_btn.clone(),
            svc_running: Cell::new(false),
            enabled_sw: enabled_sw.clone(),
            dry_sw: dry_sw.clone(),
            dry_run_btn: dry_run_btn.clone(),
            cfg_err,
            rules_grp: rules_grp.clone(),
            empty_row,
            rule_rows: RefCell::new(Vec::new()),
            rule_handles: RefCell::new(Vec::new()),
            sugg_grp: sugg_grp.clone(),
            sugg_rows: RefCell::new(Vec::new()),
            activity_grp: activity_grp.clone(),
            act_empty,
            act_rows: RefCell::new(Vec::new()),
            dry_target: RefCell::new(None),
            page_dry_rows: RefCell::new(Vec::new()),
            active_rule_ids: RefCell::new(BTreeSet::new()),
            cfg: RefCell::new(cfg),
            rules: RefCell::new(parsed_rules),
            quiet: Cell::new(true),
        });

        // Wire service toggle
        let ui_svc = Rc::downgrade(&ui);
        svc_btn.connect_clicked(move |_| {
            let Some(u) = ui_svc.upgrade() else { return };
            let running = u.svc_running.get();
            let hub = Rc::clone(&u.ctx.hub);
            if running {
                confirm_dialog(
                    &u.ctx.window,
                    "Stop background service?",
                    "Stopping the service pauses automation rules, keyboard effects and background update checks.",
                    "Stop",
                    true,
                    move || {
                        hub.send(GuiCommand::ControlAsusiusd(ServiceAction::Stop));
                    },
                );
            } else {
                hub.send(GuiCommand::ControlAsusiusd(ServiceAction::Start));
            }
        });

        // Wire global flags
        let ui_e1 = Rc::downgrade(&ui);
        enabled_sw.connect_active_notify(move |sw| {
            let Some(u) = ui_e1.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = sw.is_active();
            let prev = {
                let mut c = u.cfg.borrow_mut();
                let prev = c.automation.enabled;
                c.automation.enabled = on;
                prev
            };
            u.ctx.hub.send(GuiCommand::PatchAppConfig {
                patch: ConfigPatch::SetAutomationEnabled {
                    expected: Some(prev),
                    value: on,
                },
                reload_daemon: true,
            });
            update_run_rules_subtitle(&u);
        });

        let ui_e2 = Rc::downgrade(&ui);
        dry_sw.connect_active_notify(move |sw| {
            let Some(u) = ui_e2.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = sw.is_active();
            let prev = {
                let mut c = u.cfg.borrow_mut();
                let prev = c.automation.dry_run;
                c.automation.dry_run = on;
                prev
            };
            u.ctx.hub.send(GuiCommand::PatchAppConfig {
                patch: ConfigPatch::SetAutomationDryRun {
                    expected: Some(prev),
                    value: on,
                },
                reload_daemon: true,
            });
        });

        // Wire page-level dry run button
        let ui_dr = Rc::downgrade(&ui);
        dry_run_btn.connect_clicked(move |btn| {
            let Some(u) = ui_dr.upgrade() else { return };
            btn.set_sensitive(false);
            *u.dry_target.borrow_mut() = None;
            u.ctx.hub.send(GuiCommand::AutomationDryRun { rule: None });
        });

        // Wire Add rule button and empty CTA
        let ui_add = Rc::downgrade(&ui);
        add_btn.connect_clicked(move |_| {
            if let Some(u) = ui_add.upgrade() {
                open_rule_dialog(&u, None);
            }
        });
        let ui_empty_add = Rc::downgrade(&ui);
        create_empty_btn.connect_clicked(move |_| {
            if let Some(u) = ui_empty_add.upgrade() {
                open_rule_dialog(&u, None);
            }
        });

        let sim_results: Rc<RefCell<Vec<gtk4::Widget>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let ui_sim = Rc::downgrade(&ui);
            let sim_exp_c = sim_exp.downgrade();
            let sim_pwr_c = sim_pwr.downgrade();
            let sim_bat_c = sim_bat.downgrade();
            let sim_apps_c = sim_apps.downgrade();
            let sim_day_c = sim_day.downgrade();
            let sim_time_c = sim_time.downgrade();
            let sim_prof_c = sim_prof.downgrade();
            let sim_res_c = Rc::clone(&sim_results);
            sim_btn.connect_clicked(move |_| {
                let (
                    Some(u),
                    Some(sim_exp_w),
                    Some(sim_pwr_w),
                    Some(sim_bat_w),
                    Some(sim_apps_w),
                    Some(sim_day_w),
                    Some(sim_time_w),
                    Some(sim_prof_w),
                ) = (
                    ui_sim.upgrade(),
                    sim_exp_c.upgrade(),
                    sim_pwr_c.upgrade(),
                    sim_bat_c.upgrade(),
                    sim_apps_c.upgrade(),
                    sim_day_c.upgrade(),
                    sim_time_c.upgrade(),
                    sim_prof_c.upgrade(),
                )
                else {
                    return;
                };
                for w in sim_res_c.borrow_mut().drain(..) {
                    sim_exp_w.remove(&w);
                }
                let Some(mins) = parse_hhmm_minutes(&sim_time_w.text()) else {
                    let err_row = info_row(
                        "Invalid time",
                        "Enter time as HH:MM between 00:00 and 23:59.",
                        "dialog-warning-symbolic",
                    );
                    sim_exp_w.add_row(&err_row);
                    sim_res_c.borrow_mut().push(err_row.upcast());
                    return;
                };
                let (apps, desktop_ids) = parse_simulated_apps(&sim_apps_w.text());
                let prof = match sim_prof_w.selected() {
                    0 => "quiet",
                    2 => "performance",
                    _ => "balanced",
                };
                let world = WorldState {
                    now_unix_s: 1_700_000_000,
                    local_minutes: mins,
                    weekday: (sim_day_w.selected() as usize).min(6),
                    on_ac: Some(sim_pwr_w.selected() == 0),
                    battery: Some(sim_bat_w.value().round().clamp(0.0, 100.0) as u8),
                    apps,
                    desktop_ids,
                    profile: Some(prof.into()),
                };
                let rules = u.rules.borrow();
                let mut built = Vec::new();
                for item in simulate_rules_summary(&rules, &world) {
                    let row = adw::ActionRow::new();
                    row.set_title(&esc(&item.title));
                    row.set_subtitle(&esc(&item.subtitle));
                    row.set_subtitle_lines(0);
                    let pill = pill_label(&item.badge, item.tone);
                    row.add_suffix(&pill);
                    sim_exp_w.add_row(&row);
                    built.push(row.upcast());
                }
                *sim_res_c.borrow_mut() = built;
            });
        }

        ui.quiet.set(false);
        update_run_rules_subtitle(&ui);
        rebuild_rules_and_suggestions(&ui);

        let prefs = prefs_scroll_page(&[&rules_grp, &sugg_grp, &g_svc, &activity_grp]);
        prefs.set_vexpand(true);
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&svc_banner);
        root.append(&prefs);

        Self { root, ui }
    }
}

impl PageWidget for AutomationPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        reload_from_disk(&self.ui);
        self.ui.ctx.hub.send(GuiCommand::FetchDaemonActivity);
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        self.ui.svc_running.set(status.running);
        self.ui.svc_banner.set_revealed(!status.running);
        if status.running {
            set_pill_tone(&self.ui.svc_pill, "Running", "ok");
            self.ui.svc_btn.set_label("Stop");
            self.ui.svc_btn.remove_css_class("suggested-action");
            let n = status.active_rules.len();
            let mut sub = format!("Running · {n} rule{} active", if n == 1 { "" } else { "s" });
            if self.ui.cfg.borrow().automation.dry_run {
                sub.push_str(" · simulate changes");
            }
            if !status.version.is_empty() {
                sub.push_str(&format!(" · v{}", status.version));
            }
            self.ui.svc_row.set_subtitle(&esc(&sub));
        } else {
            set_pill_tone(&self.ui.svc_pill, "Stopped", "dim");
            self.ui.svc_btn.set_label("Start");
            self.ui.svc_btn.add_css_class("suggested-action");
            self.ui
                .svc_row
                .set_subtitle("Stopped. Rules and software lighting effects are paused.");
        }
        update_run_rules_subtitle(&self.ui);

        let active_set: BTreeSet<String> = if status.running {
            status.active_rules.iter().cloned().collect()
        } else {
            BTreeSet::new()
        };
        *self.ui.active_rule_ids.borrow_mut() = active_set;
        mark_active_badges(&self.ui);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::ActionOk(msg) if msg == "Saved" || msg.starts_with("Saved ·") => {
                rebuild_rules_and_suggestions(&self.ui);
                self.ui.ctx.hub.send(GuiCommand::FetchDaemonActivity);
            }
            GuiEvent::DaemonActivityLoaded(lines) => {
                render_activity_lines(&self.ui, lines);
            }
            GuiEvent::AutomationDryRunLoaded(res) => {
                self.ui.dry_run_btn.set_sensitive(true);
                render_dry_run_result(&self.ui, res);
            }
            _ => {}
        }
    }
}

fn update_run_rules_subtitle(ui: &UiRefs) {
    let enabled = ui.cfg.borrow().automation.enabled;
    let running = ui.svc_running.get();
    let msg = match (enabled, running) {
        (true, true) => "Saved preference on · rules run automatically.",
        (true, false) => "Saved preference on · paused while background service is stopped.",
        (false, _) => "Saved preference off · rules stay paused even when the service runs.",
    };
    ui.enabled_sw.set_subtitle(msg);
}

fn reload_from_disk(ui: &Rc<UiRefs>) {
    let (cfg, err) = match AppConfig::load(Some(&config_path())) {
        Ok(c) => match parse_rules_from_values(&c.automation.rules) {
            Ok(rules) => {
                *ui.rules.borrow_mut() = rules;
                (c, None)
            }
            Err(e) => {
                ui.rules.borrow_mut().clear();
                (c, Some(e.to_string()))
            }
        },
        Err(e) => {
            ui.rules.borrow_mut().clear();
            (AppConfig::default(), Some(e.to_string()))
        }
    };

    ui.quiet.set(true);
    ui.enabled_sw.set_active(cfg.automation.enabled);
    ui.dry_sw.set_active(cfg.automation.dry_run);
    *ui.cfg.borrow_mut() = cfg;
    ui.quiet.set(false);
    update_run_rules_subtitle(ui);

    if let Some(ref msg) = err {
        ui.cfg_err.set_subtitle(&esc(&format!(
            "Fix ~/.config/asusius/config.json to load rules cleanly ({msg})"
        )));
        ui.cfg_err.set_visible(true);
    } else {
        ui.cfg_err.set_visible(false);
    }
    rebuild_rules_and_suggestions(ui);
}

fn persist_rules(ui: &Rc<UiRefs>, toast_msg: Option<&str>) {
    let (prev_rules, next_rules) = {
        let rules = ui.rules.borrow();
        let mut cfg = ui.cfg.borrow_mut();
        let prev = cfg.automation.rules.clone();
        let next: Vec<serde_json::Value> = rules.iter().map(AutomationRule::to_value).collect();
        cfg.automation.rules = next.clone();
        (prev, next)
    };
    rebuild_rules_and_suggestions(ui);
    ui.ctx.hub.send(GuiCommand::PatchAppConfig {
        patch: ConfigPatch::SetAutomationRules {
            expected: Some(prev_rules),
            rules: next_rules,
        },
        reload_daemon: true,
    });
    if let Some(msg) = toast_msg {
        (ui.ctx.toast)(msg);
    }
}

fn mark_active_badges(ui: &Rc<UiRefs>) {
    let active = ui.active_rule_ids.borrow();
    for h in ui.rule_handles.borrow().iter() {
        h.badge.set_visible(active.contains(&h.rule_id));
    }
}

fn build_rule_when_then_body(
    name: &str,
    trigger_desc: &str,
    actions: &[RuleAction],
    priority: Option<i32>,
) -> gtk4::Box {
    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    vbox.set_hexpand(true);
    vbox.set_valign(gtk4::Align::Center);

    let title_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let title = gtk4::Label::new(Some(name));
    title.add_css_class("heading");
    title.set_xalign(0.0);
    title.set_wrap(true);
    title.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    title_row.append(&title);
    if let Some(prio) = priority {
        let p_pill = pill_label(&format!("priority {prio}"), "dim");
        p_pill.set_valign(gtk4::Align::Center);
        title_row.append(&p_pill);
    }
    vbox.append(&title_row);

    let when_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let when_pill = pill_label("When", "dim");
    when_pill.set_valign(gtk4::Align::Center);
    let when_lbl = gtk4::Label::new(Some(trigger_desc));
    when_lbl.add_css_class("caption");
    when_lbl.add_css_class("dim-label");
    when_lbl.set_xalign(0.0);
    when_lbl.set_hexpand(true);
    when_lbl.set_wrap(true);
    when_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    when_row.append(&when_pill);
    when_row.append(&when_lbl);
    vbox.append(&when_row);

    let acts_txt = if actions.is_empty() {
        "No action configured".to_string()
    } else {
        actions
            .iter()
            .map(RuleAction::describe)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let then_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let then_pill = pill_label("Then", "ok");
    then_pill.set_valign(gtk4::Align::Center);
    let then_lbl = gtk4::Label::new(Some(&acts_txt));
    then_lbl.add_css_class("caption");
    then_lbl.add_css_class("dim-label");
    then_lbl.set_xalign(0.0);
    then_lbl.set_hexpand(true);
    then_lbl.set_wrap(true);
    then_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    then_row.append(&then_pill);
    then_row.append(&then_lbl);
    vbox.append(&then_row);

    vbox
}

fn rebuild_rules_and_suggestions(ui: &Rc<UiRefs>) {
    // 1. Rules
    {
        let mut rows = ui.rule_rows.borrow_mut();
        clear_pref_group_rows(&ui.rules_grp, &mut rows);
        ui.rule_handles.borrow_mut().clear();
    }
    let rules = ui.rules.borrow().clone();
    ui.empty_row.set_visible(rules.is_empty());
    let active = ui.active_rule_ids.borrow().clone();

    for rule in &rules {
        let row = adw::PreferencesRow::new();
        row.set_activatable(false);

        let outer = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        outer.set_margin_top(10);
        outer.set_margin_bottom(10);
        outer.set_margin_start(14);
        outer.set_margin_end(14);

        let click_zone = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        click_zone.set_hexpand(true);
        let ico = gtk4::Image::from_icon_name(trigger_icon(&rule.trigger));
        ico.set_valign(gtk4::Align::Center);
        click_zone.append(&ico);

        let mid = build_rule_when_then_body(
            &rule.name,
            &rule.trigger.describe(),
            &rule.actions,
            if rule.priority != 50 {
                Some(rule.priority)
            } else {
                None
            },
        );
        click_zone.append(&mid);

        let ui_ed = Rc::downgrade(ui);
        let rid_ed = rule.id.clone();
        let gesture = gtk4::GestureClick::new();
        gesture.set_button(gtk4::gdk::BUTTON_PRIMARY);
        gesture.connect_released(move |_, _, _, _| {
            if let Some(u) = ui_ed.upgrade() {
                open_rule_dialog(&u, Some(&rid_ed));
            }
        });
        click_zone.add_controller(gesture);
        outer.append(&click_zone);

        let right_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        right_box.set_valign(gtk4::Align::Center);
        let badge = pill_label("Active", "accent");
        badge.set_visible(active.contains(&rule.id));
        right_box.append(&badge);

        let sw = gtk4::Switch::new();
        sw.set_active(rule.enabled);
        sw.set_valign(gtk4::Align::Center);
        sw.set_tooltip_text(Some("Enable rule"));
        a11y_name(&sw, &format!("Enable rule {}", rule.name));
        let ui_sw = Rc::downgrade(ui);
        let rid_sw = rule.id.clone();
        sw.connect_active_notify(move |s| {
            let Some(u) = ui_sw.upgrade() else { return };
            let on = s.is_active();
            let changed = {
                let mut rs = u.rules.borrow_mut();
                if let Some(r) = rs.iter_mut().find(|r| r.id == rid_sw) {
                    if r.enabled != on {
                        r.enabled = on;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if changed {
                persist_rules(&u, None);
            }
        });
        right_box.append(&sw);
        right_box.append(&gtk4::Image::from_icon_name("go-next-symbolic"));
        outer.append(&right_box);
        row.set_child(Some(&outer));

        let w: gtk4::Widget = row.upcast();
        ui.rules_grp.add(&w);
        ui.rule_rows.borrow_mut().push(w);
        ui.rule_handles.borrow_mut().push(RuleRowHandle {
            rule_id: rule.id.clone(),
            badge,
        });
    }

    // 2. Quick Presets (Suggestions) — hide already-added presets by name or trigger face
    {
        let mut srows = ui.sugg_rows.borrow_mut();
        clear_pref_group_rows(&ui.sugg_grp, &mut srows);
    }
    let existing_names: BTreeSet<String> =
        rules.iter().map(|r| r.name.to_ascii_lowercase()).collect();
    let existing_faces: BTreeSet<&'static str> =
        rules.iter().map(|r| trigger_face_key(&r.trigger)).collect();

    let mut shown_presets = 0usize;
    for pval in quick_presets() {
        let Ok(prule) = AutomationRule::from_value(&pval, 0) else {
            continue;
        };
        if existing_names.contains(&prule.name.to_ascii_lowercase())
            || existing_faces.contains(trigger_face_key(&prule.trigger))
        {
            continue;
        }
        shown_presets += 1;
        let row = adw::PreferencesRow::new();
        row.set_activatable(false);
        let outer = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        outer.set_margin_top(10);
        outer.set_margin_bottom(10);
        outer.set_margin_start(14);
        outer.set_margin_end(14);
        let ico = gtk4::Image::from_icon_name(trigger_icon(&prule.trigger));
        ico.set_valign(gtk4::Align::Center);
        outer.append(&ico);
        outer.append(&build_rule_when_then_body(
            &prule.name,
            &prule.trigger.describe(),
            &prule.actions,
            None,
        ));
        let add_p_btn = action_button("Add", "flat", None);
        add_p_btn.set_valign(gtk4::Align::Center);
        let ui_p = Rc::downgrade(ui);
        let p_clone = prule.clone();
        add_p_btn.connect_clicked(move |_| {
            let Some(u) = ui_p.upgrade() else { return };
            let mut next_rule = p_clone.clone();
            {
                let mut rs = u.rules.borrow_mut();
                let taken: BTreeSet<String> = rs.iter().map(|r| r.id.clone()).collect();
                next_rule.id = unique_rule_id(&next_rule.name, &taken);
                rs.push(next_rule.clone());
            }
            persist_rules(&u, Some(&format!("Added “{}”", next_rule.name)));
        });
        outer.append(&add_p_btn);
        row.set_child(Some(&outer));
        let w: gtk4::Widget = row.upcast();
        ui.sugg_grp.add(&w);
        ui.sugg_rows.borrow_mut().push(w);
        if shown_presets >= 3 {
            break;
        }
    }
    ui.sugg_grp.set_visible(shown_presets > 0);
}

fn render_activity_lines(ui: &Rc<UiRefs>, lines: &[String]) {
    {
        let mut arows = ui.act_rows.borrow_mut();
        clear_pref_group_rows(&ui.activity_grp, &mut arows);
    }
    let name_map: std::collections::HashMap<String, String> = ui
        .rules
        .borrow()
        .iter()
        .map(|r| (r.id.clone(), r.name.clone()))
        .collect();

    let mut rendered = 0usize;
    for raw in lines.iter().take(20) {
        if let Ok(obj) = serde_json::from_str::<Value>(raw) {
            let kind = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if kind == "conflict" {
                continue;
            }
            let mut detail = obj
                .get("detail")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let dry = obj
                .get("dry_run")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if dry && !detail.starts_with("dry run") {
                detail = format!("dry run: {detail}");
            }
            let title = if let Some(first) = detail.chars().next() {
                format!("{}{}", first.to_uppercase(), &detail[first.len_utf8()..])
            } else {
                raw.clone()
            };
            let rule_id = obj.get("rule").and_then(|v| v.as_str()).unwrap_or("");
            let rule_lbl = name_map.get(rule_id).map(String::as_str).unwrap_or(rule_id);
            let time_raw = obj.get("time").and_then(|v| v.as_str()).unwrap_or("");
            let hm = if time_raw.len() >= 16 {
                &time_raw[11..16]
            } else {
                time_raw
            };
            let kind_lbl = match kind {
                "activate" => "Started",
                "deactivate" => "Ended",
                "apply" => "Applied",
                "restore" => "Restored",
                "error" => "Failed",
                _ => kind,
            };
            let ico = match kind {
                "error" => "dialog-warning-symbolic",
                "restore" => "edit-undo-symbolic",
                "activate" => "media-playback-start-symbolic",
                "deactivate" => "media-playback-stop-symbolic",
                _ => "emblem-ok-symbolic",
            };
            let r = adw::ActionRow::new();
            r.set_title(&esc(&title));
            r.set_subtitle(&esc(&format!("{hm} · {kind_lbl} · {rule_lbl}")));
            r.set_subtitle_lines(0);
            r.add_prefix(&gtk4::Image::from_icon_name(ico));
            let w: gtk4::Widget = r.upcast();
            ui.activity_grp.add(&w);
            ui.act_rows.borrow_mut().push(w);
            rendered += 1;
            if rendered >= 8 {
                break;
            }
        } else {
            let r = adw::ActionRow::new();
            r.set_title(&esc(raw));
            let w: gtk4::Widget = r.upcast();
            ui.activity_grp.add(&w);
            ui.act_rows.borrow_mut().push(w);
            rendered += 1;
            if rendered >= 8 {
                break;
            }
        }
    }
    ui.act_empty.set_visible(rendered == 0);
}

fn render_dry_run_result(ui: &Rc<UiRefs>, res: &Result<Value, String>) {
    let target = ui.dry_target.borrow_mut().take();
    if let Some(tgt) = target {
        if let Some(b) = tgt.test_btn.upgrade() {
            b.set_sensitive(true);
        }
        let Some(test_g) = tgt.test_g.upgrade() else {
            return;
        };
        {
            let mut rows = tgt.test_rows.borrow_mut();
            clear_pref_group_rows(&test_g, &mut rows);
        }
        match res {
            Ok(val) => {
                let matched_any = val
                    .get("matched")
                    .and_then(|v| v.as_array())
                    .is_some_and(|a| !a.is_empty());
                let head = adw::ActionRow::new();
                head.set_title(if matched_any {
                    "Matches right now"
                } else {
                    "Not matching right now"
                });
                head.set_subtitle(if matched_any {
                    "Its actions would apply now"
                } else {
                    "Its actions would apply when the trigger starts"
                });
                head.add_prefix(&gtk4::Image::from_icon_name(if matched_any {
                    "emblem-ok-symbolic"
                } else {
                    "media-playback-pause-symbolic"
                }));
                let hw: gtk4::Widget = head.upcast();
                test_g.add(&hw);
                tgt.test_rows.borrow_mut().push(hw);

                if let Some(acts) = val.get("actions").and_then(|v| v.as_array()) {
                    for a in acts {
                        let act_lbl = a.get("action").and_then(|v| v.as_str()).unwrap_or("Action");
                        let detail = a.get("detail").and_then(|v| v.as_str()).unwrap_or("");
                        let ok = a.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                        let row = adw::ActionRow::new();
                        row.set_title(&esc(act_lbl));
                        row.set_subtitle(&esc(detail));
                        row.set_subtitle_lines(0);
                        row.add_suffix(&pill_label(
                            if ok { "OK" } else { "Error" },
                            if ok { "accent" } else { "err" },
                        ));
                        let rw: gtk4::Widget = row.upcast();
                        test_g.add(&rw);
                        tgt.test_rows.borrow_mut().push(rw);
                    }
                }
            }
            Err(e) => {
                let r = info_row("Test failed", e, "dialog-warning-symbolic");
                let rw: gtk4::Widget = r.upcast();
                test_g.add(&rw);
                tgt.test_rows.borrow_mut().push(rw);
            }
        }
        return;
    }

    // Page-level dry run
    {
        let mut prows = ui.page_dry_rows.borrow_mut();
        for w in prows.drain(..) {
            ui.rules_grp.remove(&w);
        }
    }
    match res {
        Ok(val) => {
            let matched: Vec<String> = val
                .get("matched")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let winners_n = val
                .get("winners")
                .and_then(|v| v.as_object())
                .map(|m| m.len())
                .unwrap_or(0);
            let msg = if matched.is_empty() {
                "Dry run: no enabled rules match current state".to_string()
            } else {
                format!(
                    "Dry run: {} matching ({}) · {winners_n} winning action(s)",
                    matched.len(),
                    matched.join(", ")
                )
            };
            (ui.ctx.toast)(&msg);
        }
        Err(e) => (ui.ctx.toast)(&format!("Dry run failed: {e}")),
    }
}

fn open_rule_dialog(ui: &Rc<UiRefs>, edit_rule_id: Option<&str>) {
    let existing =
        edit_rule_id.and_then(|rid| ui.rules.borrow().iter().find(|r| r.id == rid).cloned());
    let parent_win = ui.ctx.window.clone();
    let dlg = adw::Dialog::builder()
        .title(if existing.is_some() {
            "Edit rule"
        } else {
            "New rule"
        })
        .content_width(560)
        .content_height(720)
        .build();

    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    let cancel_btn = gtk4::Button::with_label("Cancel");
    let dlg_c = dlg.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(d) = dlg_c.upgrade() {
            d.close();
        }
    });
    hb.pack_start(&cancel_btn);

    let save_btn = gtk4::Button::with_label("Save");
    save_btn.add_css_class("suggested-action");
    hb.pack_end(&save_btn);
    tv.add_top_bar(&hb);

    let prefs = adw::PreferencesPage::new();
    tv.set_content(Some(&prefs));
    dlg.set_child(Some(&tv));

    // Clear dry_target if dialog closes
    let ui_cl = Rc::downgrade(ui);
    dlg.connect_closed(move |_| {
        if let Some(u) = ui_cl.upgrade() {
            *u.dry_target.borrow_mut() = None;
        }
    });

    // Defaults
    let init_name = existing
        .as_ref()
        .map(|r| r.name.clone())
        .unwrap_or_default();
    let init_prio = existing.as_ref().map(|r| r.priority).unwrap_or(50);
    let init_deb = existing.as_ref().map(|r| r.debounce_s).unwrap_or(2);
    let init_restore = existing.as_ref().map(|r| r.restore).unwrap_or(true);
    let init_trig = existing
        .as_ref()
        .map(|r| r.trigger.clone())
        .unwrap_or_else(|| RuleTrigger::App { names: Vec::new() });
    let init_actions = existing
        .as_ref()
        .map(|r| r.actions.clone())
        .unwrap_or_default();
    let extra_actions: Vec<RuleAction> = init_actions
        .iter()
        .filter(|a| !ACTION_SPECS.iter().any(|(k, _, _)| *k == a.action_type))
        .cloned()
        .collect();

    // Group 1: Metadata
    let g_meta = adw::PreferencesGroup::new();
    let name_entry = adw::EntryRow::new();
    name_entry.set_title("Name");
    name_entry.set_text(&init_name);
    let prio_spin = adw::SpinRow::with_range(-100.0, 100.0, 5.0);
    prio_spin.set_title("Priority");
    prio_spin.set_subtitle("Wins over lower-priority rules that change the same setting");
    prio_spin.set_value(f64::from(init_prio));
    let deb_spin = adw::SpinRow::with_range(0.0, 600.0, 1.0);
    deb_spin.set_title("Wait before acting");
    deb_spin.set_subtitle("Seconds the trigger must hold, both ways");
    deb_spin.set_value(f64::from(init_deb));
    let restore_sw = adw::SwitchRow::new();
    restore_sw.set_title("Restore when it ends");
    restore_sw.set_subtitle("Put back what was set before the rule started");
    restore_sw.set_active(init_restore);
    g_meta.add(&name_entry);
    g_meta.add(&prio_spin);
    g_meta.add(&deb_spin);
    g_meta.add(&restore_sw);
    prefs.add(&g_meta);

    // Group 2: Trigger ("When")
    let g_when = adw::PreferencesGroup::new();
    g_when.set_title("When");
    let trig_titles: Vec<&str> = TRIGGERS.iter().map(|(_, t, _)| *t).collect();
    let trig_dd = adw::ComboRow::new();
    trig_dd.set_title("Trigger");
    trig_dd.set_model(Some(&gtk4::StringList::new(&trig_titles)));
    let init_face = trigger_face_key(&init_trig);
    let trig_idx = TRIGGERS
        .iter()
        .position(|(k, _, _)| *k == init_face)
        .unwrap_or(0);
    trig_dd.set_selected(trig_idx as u32);
    g_when.add(&trig_dd);

    // Battery trigger rows
    let (init_below, init_lvl, init_hyst) = match &init_trig {
        RuleTrigger::Battery {
            below,
            above,
            hysteresis,
        } => (above.is_none(), below.or(*above).unwrap_or(20), *hysteresis),
        _ => (true, 20, 3),
    };
    let lvl_dir = adw::ComboRow::new();
    lvl_dir.set_title("Condition");
    lvl_dir.set_model(Some(&gtk4::StringList::new(&[
        "At or below",
        "At or above",
    ])));
    lvl_dir.set_selected(if init_below { 0 } else { 1 });

    let lvl_spin = adw::SpinRow::with_range(1.0, 99.0, 1.0);
    lvl_spin.set_title("Battery level");
    lvl_spin.set_subtitle("Percent");
    lvl_spin.set_value(f64::from(init_lvl));

    let hyst_spin = adw::SpinRow::with_range(0.0, 20.0, 1.0);
    hyst_spin.set_title("Hysteresis (%)");
    hyst_spin.set_subtitle("Prevents flapping near the threshold");
    hyst_spin.set_value(f64::from(init_hyst));

    // App trigger rows
    let init_apps = match &init_trig {
        RuleTrigger::App { names } => names.join(", "),
        _ => String::new(),
    };
    let apps_entry = adw::EntryRow::new();
    apps_entry.set_title("Programs, comma-separated");
    apps_entry.set_text(&init_apps);
    let pick_app_btn = action_button("Pick…", "flat", Some("list-add-symbolic"));
    pick_app_btn.set_valign(gtk4::Align::Center);
    a11y_name(&pick_app_btn, "Pick running or installed app");
    {
        let ctx_p = ui.ctx.clone();
        let ae_p = apps_entry.downgrade();
        pick_app_btn.connect_clicked(move |_| {
            let ae2 = ae_p.clone();
            open_app_picker_dialog(&ctx_p, "Pick running or installed app", move |tok| {
                if let Some(e) = ae2.upgrade() {
                    e.set_text(&append_csv_token(&e.text(), &tok));
                }
            });
        });
    }
    apps_entry.add_suffix(&pick_app_btn);
    let apps_hint = info_row(
        "Matched against running processes",
        "Executable names (steam, gamescope, Hades.exe) or desktop ids (com.valvesoftware.Steam). Window focus is not visible to apps on GNOME Wayland.",
        "dialog-information-symbolic",
    );

    // Schedule trigger rows
    let (init_days, init_start, init_end) = match &init_trig {
        RuleTrigger::Schedule { days, start, end } => (days.clone(), start.clone(), end.clone()),
        _ => (
            DAYS.iter().map(|s| (*s).to_string()).collect(),
            "22:00".to_string(),
            "07:00".to_string(),
        ),
    };
    let days_row = adw::ActionRow::new();
    days_row.set_title("Days");
    let days_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    days_box.set_valign(gtk4::Align::Center);
    days_box.add_css_class("linked");
    let mut day_btns: Vec<(&'static str, gtk4::ToggleButton)> = Vec::new();
    for day in DAYS {
        let mut ch = day.chars();
        let cap = match (ch.next(), ch.next()) {
            (Some(a), Some(b)) => format!("{}{}", a.to_uppercase(), b),
            _ => day.to_string(),
        };
        let b = gtk4::ToggleButton::with_label(&cap);
        b.set_active(init_days.iter().any(|d| d == day));
        days_box.append(&b);
        day_btns.push((day, b));
    }
    days_row.add_suffix(&days_box);

    let start_entry = adw::EntryRow::new();
    start_entry.set_title("From (HH:MM)");
    start_entry.set_text(&init_start);
    let end_entry = adw::EntryRow::new();
    end_entry.set_title("Until (HH:MM)");
    end_entry.set_text(&init_end);

    // Profile trigger row
    let init_prof_val = match &init_trig {
        RuleTrigger::Profile { value } => value.as_str(),
        _ => "performance",
    };
    let prof_trig = adw::ComboRow::new();
    prof_trig.set_title("Profile");
    prof_trig.set_model(Some(&gtk4::StringList::new(&[
        "Quiet",
        "Balanced",
        "Performance",
    ])));
    prof_trig.set_selected(
        PROFILES
            .iter()
            .position(|&p| p == init_prof_val)
            .unwrap_or(2) as u32,
    );

    let bat_rows: Vec<gtk4::Widget> = vec![
        lvl_dir.clone().upcast(),
        lvl_spin.clone().upcast(),
        hyst_spin.clone().upcast(),
    ];
    let app_rows: Vec<gtk4::Widget> = vec![apps_entry.clone().upcast(), apps_hint.upcast()];
    let sched_rows: Vec<gtk4::Widget> = vec![
        days_row.upcast(),
        start_entry.clone().upcast(),
        end_entry.clone().upcast(),
    ];
    let prof_rows: Vec<gtk4::Widget> = vec![prof_trig.clone().upcast()];

    for w in bat_rows
        .iter()
        .chain(app_rows.iter())
        .chain(sched_rows.iter())
        .chain(prof_rows.iter())
    {
        g_when.add(w);
    }
    prefs.add(&g_when);

    // Group 3: Actions ("Then") — 7 multi-action composition rows
    let g_then = adw::PreferencesGroup::new();
    g_then.set_title("Then");
    g_then.set_description(Some("Switch on what the rule should change."));

    enum ActionEditor {
        Profile(adw::ComboRow),
        KbdColour(gtk4::ColorDialogButton),
        KbdBrightness(adw::ComboRow),
        ChargeLimit(adw::SpinRow),
        PanelOverdrive(adw::SwitchRow),
        RefreshRate(adw::SpinRow),
        Ppd(adw::ComboRow),
        Effect(adw::ComboRow),
    }

    enum WeakActionEditor {
        Profile(glib::WeakRef<adw::ComboRow>),
        KbdColour(glib::WeakRef<gtk4::ColorDialogButton>),
        KbdBrightness(glib::WeakRef<adw::ComboRow>),
        ChargeLimit(glib::WeakRef<adw::SpinRow>),
        PanelOverdrive(glib::WeakRef<adw::SwitchRow>),
        RefreshRate(glib::WeakRef<adw::SpinRow>),
        Ppd(glib::WeakRef<adw::ComboRow>),
        Effect(glib::WeakRef<adw::ComboRow>),
    }

    impl ActionEditor {
        fn downgrade(&self) -> WeakActionEditor {
            match self {
                Self::Profile(r) => WeakActionEditor::Profile(r.downgrade()),
                Self::KbdColour(r) => WeakActionEditor::KbdColour(r.downgrade()),
                Self::KbdBrightness(r) => WeakActionEditor::KbdBrightness(r.downgrade()),
                Self::ChargeLimit(r) => WeakActionEditor::ChargeLimit(r.downgrade()),
                Self::PanelOverdrive(r) => WeakActionEditor::PanelOverdrive(r.downgrade()),
                Self::RefreshRate(r) => WeakActionEditor::RefreshRate(r.downgrade()),
                Self::Ppd(r) => WeakActionEditor::Ppd(r.downgrade()),
                Self::Effect(r) => WeakActionEditor::Effect(r.downgrade()),
            }
        }
    }

    let mut action_widgets: Vec<(&'static str, adw::ExpanderRow, ActionEditor)> = Vec::new();
    for (kind, title, sub) in ACTION_SPECS {
        let existing_act = init_actions.iter().find(|a| a.action_type == kind);
        let exp = adw::ExpanderRow::new();
        exp.set_title(title);
        exp.set_subtitle(sub);
        exp.set_show_enable_switch(true);
        exp.set_enable_expansion(existing_act.is_some());
        exp.set_expanded(false);

        let editor = match kind {
            "profile" => {
                let cur = existing_act
                    .and_then(|a| a.params.get("value").and_then(|v| v.as_str()))
                    .unwrap_or("performance");
                let r = adw::ComboRow::new();
                r.set_title("Set to");
                r.set_model(Some(&gtk4::StringList::new(&[
                    "Quiet",
                    "Balanced",
                    "Performance",
                ])));
                r.set_selected(PROFILES.iter().position(|&p| p == cur).unwrap_or(2) as u32);
                exp.add_row(&r);
                ActionEditor::Profile(r)
            }
            "kbd_colour" => {
                let hex = existing_act
                    .and_then(|a| {
                        a.params
                            .get("colour")
                            .or_else(|| a.params.get("color"))
                            .and_then(|v| v.as_str())
                    })
                    .unwrap_or("#9e2a47");
                let rgb = parse_hex_color_rgb(hex).unwrap_or([158, 42, 71]);
                let dlg_c = gtk4::ColorDialog::new();
                dlg_c.set_with_alpha(false);
                let btn = gtk4::ColorDialogButton::new(Some(dlg_c));
                btn.set_rgba(&rgba_from_rgb(rgb));
                btn.set_valign(gtk4::Align::Center);
                let r = adw::ActionRow::new();
                r.set_title("Colour");
                r.add_suffix(&btn);
                exp.add_row(&r);
                ActionEditor::KbdColour(btn)
            }
            "kbd_brightness" => {
                let cur = existing_act
                    .and_then(|a| a.params.get("value").and_then(|v| v.as_u64()))
                    .unwrap_or(1)
                    .min(3) as u32;
                let r = adw::ComboRow::new();
                r.set_title("Level");
                r.set_model(Some(&gtk4::StringList::new(&BACKLIGHT_LABELS)));
                r.set_selected(cur);
                exp.add_row(&r);
                ActionEditor::KbdBrightness(r)
            }
            "charge_limit" => {
                let cur = existing_act
                    .and_then(|a| a.params.get("value").and_then(|v| v.as_i64()))
                    .unwrap_or(80)
                    .clamp(20, 100);
                let r = adw::SpinRow::with_range(20.0, 100.0, 5.0);
                r.set_title("Stop at (%)");
                r.set_value(cur as f64);
                exp.add_row(&r);
                ActionEditor::ChargeLimit(r)
            }
            "panel_overdrive" => {
                let cur = existing_act
                    .and_then(|a| a.params.get("value").and_then(|v| v.as_bool()))
                    .unwrap_or(true);
                let r = adw::SwitchRow::new();
                r.set_title("Overdrive on");
                r.set_active(cur);
                exp.add_row(&r);
                ActionEditor::PanelOverdrive(r)
            }
            "refresh_rate" => {
                let cur = existing_act
                    .and_then(|a| {
                        a.params
                            .get("value")
                            .or_else(|| a.params.get("hz"))
                            .and_then(|v| v.as_f64())
                    })
                    .unwrap_or(60.0)
                    .clamp(24.0, 500.0);
                let r = adw::SpinRow::with_range(24.0, 500.0, 1.0);
                r.set_title("Refresh rate (Hz)");
                r.set_value(cur);
                exp.add_row(&r);
                ActionEditor::RefreshRate(r)
            }
            "ppd" => {
                let cur = existing_act
                    .and_then(|a| a.params.get("value").and_then(|v| v.as_str()))
                    .unwrap_or("balanced");
                let r = adw::ComboRow::new();
                r.set_title("Set to");
                r.set_model(Some(&gtk4::StringList::new(&PPD_NAMES)));
                r.set_selected(PPD_NAMES.iter().position(|&p| p == cur).unwrap_or(1) as u32);
                exp.add_row(&r);
                ActionEditor::Ppd(r)
            }
            _ => {
                let cur = existing_act
                    .and_then(|a| a.params.get("name").and_then(|v| v.as_str()))
                    .unwrap_or("temperature");
                let mut titles = vec!["Off (hardware mode)"];
                for fx in SOFTWARE_EFFECTS {
                    titles.push(fx.title);
                }
                let sel = if cur == "off" {
                    0
                } else {
                    SOFTWARE_EFFECTS
                        .iter()
                        .position(|fx| fx.id == cur)
                        .map(|i| i + 1)
                        .unwrap_or(0)
                };
                let r = adw::ComboRow::new();
                r.set_title("Effect");
                r.set_model(Some(&gtk4::StringList::new(&titles)));
                r.set_selected(sel as u32);
                exp.add_row(&r);
                ActionEditor::Effect(r)
            }
        };

        g_then.add(&exp);
        action_widgets.push((kind, exp, editor));
    }
    prefs.add(&g_then);

    // Group 4: Check (live validation + dry run)
    let test_g = adw::PreferencesGroup::new();
    test_g.set_title("Check");
    let err_row = info_row("Not valid yet", "", "dialog-warning-symbolic");
    err_row.set_visible(false);
    test_g.add(&err_row);
    let trow = adw::ActionRow::new();
    trow.set_title("Test this rule now");
    trow.set_subtitle("Runs checks through the service without changing hardware");
    trow.add_prefix(&gtk4::Image::from_icon_name("system-run-symbolic"));
    let test_btn = action_button("Test", "", None);
    trow.add_suffix(&test_btn);
    test_g.add(&trow);
    let test_rows: Rc<RefCell<Vec<gtk4::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    prefs.add(&test_g);

    // Group 5: Delete (existing rule only)
    if let Some(ref ex) = existing {
        let g_del = adw::PreferencesGroup::new();
        let drow = adw::ActionRow::new();
        drow.set_title("Delete this rule");
        let db = action_button("Delete", "destructive-action", None);
        let ui_d = Rc::downgrade(ui);
        let del_id = ex.id.clone();
        let del_name = ex.name.clone();
        let dlg_d = dlg.downgrade();
        let parent_d = parent_win.clone();
        db.connect_clicked(move |_| {
            let ui_confirm = ui_d.clone();
            let id_confirm = del_id.clone();
            let name_confirm = del_name.clone();
            let dlg_confirm = dlg_d.clone();
            confirm_dialog(
                &parent_d,
                "Delete rule?",
                &format!("Delete “{name_confirm}”? This cannot be undone."),
                "Delete",
                true,
                move || {
                    if let Some(u) = ui_confirm.upgrade() {
                        u.rules.borrow_mut().retain(|r| r.id != id_confirm);
                        persist_rules(&u, Some(&format!("Deleted “{name_confirm}”")));
                    }
                    if let Some(d) = dlg_confirm.upgrade() {
                        d.close();
                    }
                },
            );
        });
        drow.add_suffix(&db);
        g_del.add(&drow);
        prefs.add(&g_del);
    }

    // Shared collect + validate closure
    let existing_id = existing.as_ref().map(|r| r.id.clone());
    let existing_enabled = existing.as_ref().map(|r| r.enabled).unwrap_or(true);
    let taken_ids: BTreeSet<String> = ui
        .rules
        .borrow()
        .iter()
        .filter(|r| existing_id.as_deref() != Some(r.id.as_str()))
        .map(|r| r.id.clone())
        .collect();

    let day_btns_w: Vec<(&'static str, glib::WeakRef<gtk4::ToggleButton>)> =
        day_btns.iter().map(|(d, b)| (*d, b.downgrade())).collect();
    let action_widgets_w: Vec<(
        &'static str,
        glib::WeakRef<adw::ExpanderRow>,
        WeakActionEditor,
    )> = action_widgets
        .iter()
        .map(|(k, exp, ed)| (*k, exp.downgrade(), ed.downgrade()))
        .collect();
    let bat_rows_w: Vec<glib::WeakRef<gtk4::Widget>> =
        bat_rows.iter().map(|w| w.downgrade()).collect();
    let app_rows_w: Vec<glib::WeakRef<gtk4::Widget>> =
        app_rows.iter().map(|w| w.downgrade()).collect();
    let sched_rows_w: Vec<glib::WeakRef<gtk4::Widget>> =
        sched_rows.iter().map(|w| w.downgrade()).collect();
    let prof_rows_w: Vec<glib::WeakRef<gtk4::Widget>> =
        prof_rows.iter().map(|w| w.downgrade()).collect();

    let collect_fn: Rc<dyn Fn() -> Value> = Rc::new(glib::clone!(
        #[weak]
        name_entry,
        #[weak]
        prio_spin,
        #[weak]
        deb_spin,
        #[weak]
        restore_sw,
        #[weak]
        trig_dd,
        #[weak]
        lvl_dir,
        #[weak]
        lvl_spin,
        #[weak]
        hyst_spin,
        #[weak]
        apps_entry,
        #[weak]
        start_entry,
        #[weak]
        end_entry,
        #[weak]
        prof_trig,
        #[strong]
        extra_actions,
        #[strong]
        taken_ids,
        #[strong]
        existing_id,
        #[upgrade_or]
        Value::Null,
        move || {
            let trig_key = TRIGGERS
                .get(trig_dd.selected() as usize)
                .map(|(k, _, _)| *k)
                .unwrap_or("power-ac");
            let trigger = match trig_key {
                "power-ac" => json!({"type": "power", "source": "ac"}),
                "power-battery" => json!({"type": "power", "source": "battery"}),
                "battery" => {
                    let lvl = lvl_spin.value().round() as i64;
                    let hyst = hyst_spin.value().round() as i64;
                    if lvl_dir.selected() == 0 {
                        json!({"type": "battery", "below": lvl, "hysteresis": hyst})
                    } else {
                        json!({"type": "battery", "above": lvl, "hysteresis": hyst})
                    }
                }
                "app" => {
                    let names: Vec<String> = apps_entry
                        .text()
                        .replace('\n', ",")
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect();
                    json!({"type": "app", "names": names})
                }
                "schedule" => {
                    let days: Vec<&str> = day_btns_w
                        .iter()
                        .filter(|(_, b)| b.upgrade().is_some_and(|w| w.is_active()))
                        .map(|(d, _)| *d)
                        .collect();
                    json!({
                        "type": "schedule",
                        "days": days,
                        "start": start_entry.text().trim(),
                        "end": end_entry.text().trim(),
                    })
                }
                _ => {
                    let p = PROFILES
                        .get(prof_trig.selected() as usize)
                        .copied()
                        .unwrap_or("performance");
                    json!({"type": "profile", "value": p})
                }
            };

            let mut actions: Vec<Value> = Vec::new();
            for (kind, exp_w, ed) in action_widgets_w.iter() {
                let Some(exp) = exp_w.upgrade() else {
                    continue;
                };
                if !exp.enables_expansion() {
                    continue;
                }
                let val = match ed {
                    WeakActionEditor::Profile(rw) => {
                        let Some(r) = rw.upgrade() else { continue };
                        json!({
                            "type": kind,
                            "value": PROFILES.get(r.selected() as usize).copied().unwrap_or("performance")
                        })
                    }
                    WeakActionEditor::KbdColour(btnw) => {
                        let Some(btn) = btnw.upgrade() else { continue };
                        json!({
                            "type": kind,
                            "colour": format_hex_rgb(rgb_from_rgba(&btn.rgba()))
                        })
                    }
                    WeakActionEditor::KbdBrightness(rw) => {
                        let Some(r) = rw.upgrade() else { continue };
                        json!({
                            "type": kind,
                            "value": r.selected().min(3)
                        })
                    }
                    WeakActionEditor::ChargeLimit(rw) => {
                        let Some(r) = rw.upgrade() else { continue };
                        json!({
                            "type": kind,
                            "value": r.value().round() as i64
                        })
                    }
                    WeakActionEditor::PanelOverdrive(rw) => {
                        let Some(r) = rw.upgrade() else { continue };
                        json!({
                            "type": kind,
                            "value": r.is_active()
                        })
                    }
                    WeakActionEditor::RefreshRate(rw) => {
                        let Some(r) = rw.upgrade() else { continue };
                        json!({
                            "type": kind,
                            "value": r.value().round()
                        })
                    }
                    WeakActionEditor::Ppd(rw) => {
                        let Some(r) = rw.upgrade() else { continue };
                        json!({
                            "type": kind,
                            "value": PPD_NAMES.get(r.selected() as usize).copied().unwrap_or("balanced")
                        })
                    }
                    WeakActionEditor::Effect(rw) => {
                        let Some(r) = rw.upgrade() else { continue };
                        let i = r.selected() as usize;
                        if i == 0 {
                            json!({"type": kind, "name": "off", "stop": true})
                        } else {
                            let name = SOFTWARE_EFFECTS.get(i - 1).map(|fx| fx.id).unwrap_or("off");
                            json!({"type": kind, "name": name})
                        }
                    }
                };
                actions.push(val);
            }
            for ex_a in &extra_actions {
                if let Ok(v) = serde_json::to_value(ex_a) {
                    actions.push(v);
                }
            }

            let raw_name = name_entry.text().trim().to_string();
            let name = if raw_name.is_empty() {
                String::new()
            } else {
                raw_name
            };
            let rid = existing_id.clone().unwrap_or_else(|| {
                unique_rule_id(if name.is_empty() { "rule" } else { &name }, &taken_ids)
            });
            json!({
                "id": rid,
                "name": name,
                "enabled": existing_enabled,
                "priority": prio_spin.value().round() as i64,
                "debounce_s": deb_spin.value().round() as u64,
                "restore": restore_sw.is_active(),
                "trigger": trigger,
                "actions": actions,
            })
        }
    ));

    let validate_fn: Rc<dyn Fn() -> Option<AutomationRule>> = Rc::new(glib::clone!(
        #[strong]
        collect_fn,
        #[weak]
        err_row,
        #[weak]
        save_btn,
        #[weak]
        test_btn,
        #[upgrade_or]
        None,
        move || {
            let val = collect_fn();
            match AutomationRule::from_value(&val, 0) {
                Ok(rule) => {
                    err_row.set_visible(false);
                    save_btn.set_sensitive(true);
                    test_btn.set_sensitive(true);
                    Some(rule)
                }
                Err(e) => {
                    let msg = e.to_string();
                    let short = msg.split(": ").last().unwrap_or(&msg);
                    err_row.set_subtitle(&esc(short));
                    err_row.set_visible(true);
                    save_btn.set_sensitive(false);
                    test_btn.set_sensitive(false);
                    None
                }
            }
        }
    ));

    let sync_trigger_rows: Rc<dyn Fn()> = Rc::new(glib::clone!(
        #[weak]
        trig_dd,
        #[strong]
        validate_fn,
        move || {
            let key = TRIGGERS
                .get(trig_dd.selected() as usize)
                .map(|(k, _, _)| *k)
                .unwrap_or("power-ac");
            for ww in &bat_rows_w {
                if let Some(w) = ww.upgrade() {
                    w.set_visible(key == "battery");
                }
            }
            for ww in &app_rows_w {
                if let Some(w) = ww.upgrade() {
                    w.set_visible(key == "app");
                }
            }
            for ww in &sched_rows_w {
                if let Some(w) = ww.upgrade() {
                    w.set_visible(key == "schedule");
                }
            }
            for ww in &prof_rows_w {
                if let Some(w) = ww.upgrade() {
                    w.set_visible(key == "profile");
                }
            }
            validate_fn();
        }
    ));

    // Wire validation on all inputs
    let v1 = Rc::clone(&validate_fn);
    name_entry.connect_changed(move |_| {
        v1();
    });
    let st1 = Rc::clone(&sync_trigger_rows);
    trig_dd.connect_selected_notify(move |_| st1());
    let v2 = Rc::clone(&validate_fn);
    apps_entry.connect_changed(move |_| {
        v2();
    });
    let v3 = Rc::clone(&validate_fn);
    start_entry.connect_changed(move |_| {
        v3();
    });
    let v4 = Rc::clone(&validate_fn);
    end_entry.connect_changed(move |_| {
        v4();
    });
    for (_, b) in &day_btns {
        let v = Rc::clone(&validate_fn);
        b.connect_toggled(move |_| {
            v();
        });
    }
    for (_, exp, _) in action_widgets.iter() {
        let v = Rc::clone(&validate_fn);
        exp.connect_enable_expansion_notify(move |_| {
            v();
        });
    }

    // Wire Test button
    let ui_t = Rc::downgrade(ui);
    let val_t = Rc::clone(&validate_fn);
    let tg_w = test_g.downgrade();
    let tb_w = test_btn.downgrade();
    let tr_c = Rc::clone(&test_rows);
    test_btn.connect_clicked(move |b| {
        let Some(u) = ui_t.upgrade() else { return };
        let Some(rule) = val_t() else { return };
        b.set_sensitive(false);
        *u.dry_target.borrow_mut() = Some(DryRunTarget {
            test_g: tg_w.clone(),
            test_btn: tb_w.clone(),
            test_rows: Rc::clone(&tr_c),
        });
        u.ctx.hub.send(GuiCommand::AutomationDryRun {
            rule: Some(rule.to_value()),
        });
    });

    // Wire Save button
    let ui_s = Rc::downgrade(ui);
    let val_s = Rc::clone(&validate_fn);
    let dlg_s = dlg.downgrade();
    let old_id_c = existing_id.clone();
    save_btn.connect_clicked(move |_| {
        let Some(u) = ui_s.upgrade() else { return };
        let Some(rule) = val_s() else { return };
        let running = u.svc_running.get();
        {
            let mut rs = u.rules.borrow_mut();
            if let Some(ref old) = old_id_c {
                if let Some(pos) = rs.iter().position(|r| &r.id == old) {
                    rs[pos] = rule.clone();
                } else {
                    rs.push(rule.clone());
                }
            } else {
                rs.push(rule.clone());
            }
        }
        let hint = if running {
            ""
        } else {
            " · start the service to run it"
        };
        persist_rules(&u, Some(&format!("Saved “{}”{hint}", rule.name)));
        if let Some(d) = dlg_s.upgrade() {
            d.close();
        }
    });

    sync_trigger_rows();
    dlg.present(Some(&parent_win));
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SimOutcomeRow {
    title: String,
    subtitle: String,
    badge: String,
    tone: &'static str,
}

fn parse_hhmm_minutes(raw: &str) -> Option<u32> {
    let s = raw.trim();
    let (h, m) = s.split_once(':')?;
    let hh: u32 = h.trim().parse().ok()?;
    let mm: u32 = m.trim().parse().ok()?;
    if hh < 24 && mm < 60 {
        Some(hh * 60 + mm)
    } else {
        None
    }
}

fn parse_simulated_apps(raw: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut apps = BTreeSet::new();
    let mut desktop_ids = BTreeSet::new();
    for tok in raw.split(',') {
        let low = tok.trim().to_ascii_lowercase();
        let norm = low.strip_suffix(".desktop").unwrap_or(&low);
        if norm.is_empty() {
            continue;
        }
        if norm.contains('.') && !norm.ends_with(".exe") {
            desktop_ids.insert(norm.to_string());
            if let Some((_, tail)) = norm.rsplit_once('.') {
                apps.insert(tail.to_string());
            }
        } else {
            apps.insert(norm.to_string());
        }
    }
    (apps, desktop_ids)
}

fn format_sim_action(key: &str, val: &Value) -> String {
    let v_str = match val {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "On" } else { "Off" }.into(),
        Value::Number(n) => n.to_string(),
        _ => val.to_string(),
    };
    match key {
        "profile" => format!("Power profile: {v_str}"),
        "charge_limit" => format!("Charge limit: {v_str}%"),
        "kbd_brightness" => format!("Keyboard brightness: {v_str}"),
        "refresh_rate" => format!("Refresh rate: {v_str} Hz"),
        "scenario" => format!("Power preset: {v_str}"),
        other => format!("{other}: {v_str}"),
    }
}

fn simulate_rules_summary(rules: &[AutomationRule], st: &WorldState) -> Vec<SimOutcomeRow> {
    if !rules.iter().any(|r| r.enabled) {
        return vec![SimOutcomeRow {
            title: "No enabled rules".into(),
            subtitle: "Add or enable at least one rule to simulate outcomes.".into(),
            badge: "Idle".into(),
            tone: "dim",
        }];
    }
    let preview = evaluate_rules_preview(rules, st);
    let matched: Vec<String> = preview
        .get("matched")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    if matched.is_empty() {
        return vec![SimOutcomeRow {
            title: "No rules match these conditions".into(),
            subtitle: "Hardware would keep its current baseline settings.".into(),
            badge: "No match".into(),
            tone: "dim",
        }];
    }

    let matched_names: Vec<String> = matched
        .iter()
        .map(|id| {
            rules
                .iter()
                .find(|r| &r.id == id)
                .map_or_else(|| id.clone(), |r| r.name.clone())
        })
        .collect();
    let mut rows = vec![SimOutcomeRow {
        title: format!(
            "{} rule{} matched",
            matched.len(),
            if matched.len() == 1 { "" } else { "s" }
        ),
        subtitle: matched_names.join(", "),
        badge: "Matched".into(),
        tone: "info",
    }];

    if let Some(actions) = preview.get("actions").and_then(|v| v.as_array()) {
        for act in actions {
            let key = act.get("key").and_then(|v| v.as_str()).unwrap_or("");
            let rule_id = act.get("rule").and_then(|v| v.as_str()).unwrap_or("");
            let rule_name = act.get("name").and_then(|v| v.as_str()).unwrap_or(rule_id);
            let val = act.get("value").unwrap_or(&Value::Null);
            let rule_obj = rules.iter().find(|r| r.id == rule_id);
            let prio = rule_obj.map_or(0, |r| r.priority);
            let restore_txt = if rule_obj.is_some_and(|r| r.restore) {
                "Restores on exit"
            } else {
                "Persists on exit"
            };
            let overridden: Vec<&str> = act
                .get("overrides")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            let mut sub = format!("Winner: {rule_name} (priority {prio}) · {restore_txt}");
            let (badge, tone) = if overridden.is_empty() {
                ("Applies".into(), "ok")
            } else {
                let ov_names: Vec<String> = overridden
                    .iter()
                    .map(|oid| {
                        rules
                            .iter()
                            .find(|r| r.id == *oid)
                            .map_or_else(|| (*oid).to_string(), |r| r.name.clone())
                    })
                    .collect();
                sub.push_str(&format!(" · overrides {}", ov_names.join(", ")));
                ("Conflict".into(), "warn")
            };
            rows.push(SimOutcomeRow {
                title: format_sim_action(key, val),
                subtitle: sub,
                badge,
                tone,
            });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_simulator_reports_winner_priority_conflict_and_restore_plan() {
        let low = AutomationRule {
            id: "ac-bal".into(),
            name: "AC Balanced".into(),
            enabled: true,
            priority: 30,
            debounce_s: 0,
            restore: false,
            trigger: RuleTrigger::Power {
                source: "ac".into(),
            },
            actions: vec![RuleAction {
                action_type: "profile".into(),
                params: serde_json::json!({ "value": "balanced" })
                    .as_object()
                    .unwrap()
                    .clone(),
            }],
        };
        let high = AutomationRule {
            id: "steam-perf".into(),
            name: "Steam Performance".into(),
            enabled: true,
            priority: 80,
            debounce_s: 0,
            restore: true,
            trigger: RuleTrigger::App {
                names: vec!["steam".into()],
            },
            actions: vec![RuleAction {
                action_type: "profile".into(),
                params: serde_json::json!({ "value": "performance" })
                    .as_object()
                    .unwrap()
                    .clone(),
            }],
        };
        let (apps, desktop_ids) = parse_simulated_apps("com.valvesoftware.Steam");
        let world = WorldState {
            now_unix_s: 1_700_000_000,
            local_minutes: parse_hhmm_minutes("20:30").unwrap(),
            weekday: 4,
            on_ac: Some(true),
            battery: Some(90),
            apps,
            desktop_ids,
            profile: Some("quiet".into()),
        };

        let out = simulate_rules_summary(&[low, high], &world);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].title, "2 rules matched");
        assert_eq!(out[1].title, "Power profile: performance");
        assert_eq!(out[1].badge, "Conflict");
        assert!(out[1].subtitle.contains("Steam Performance (priority 80)"));
        assert!(out[1].subtitle.contains("Restores on exit"));
        assert!(out[1].subtitle.contains("overrides AC Balanced"));
    }
}
