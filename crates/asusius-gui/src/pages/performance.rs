// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Performance page: profile cards, live strip, one-click Power scenarios,
//! Smart Game Mode configuration, firmware Power limits (PPT) with batch confirm,
//! and deduplicated firmware attribute switches.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use asusius_core::config::{AppConfig, ConfigPatch};
use asusius_core::models::{
    firmware_attr_display_title, firmware_attr_value_label, CapStatus, Capability,
    FirmwareAttribute, PowerLimit, PpdStatus, Profile,
};
use asusius_core::scenarios::{
    build_scenario_plan, slugify_scenario_id, GameModeConfig, PowerScenario, ScenarioCapabilities,
    ScenarioFieldStatus, ScenarioOwner,
};
use asusius_sys::sampler::TelemetrySnapshot;
use asusius_sys::sysfs::{AsusdCoexistenceWarning, CpuTuningState};
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    a11y_name, action_button, append_csv_token, clear_pref_group_rows, confirm_dialog, esc,
    open_app_picker_dialog, pill_label, prefs_scroll_page, wrap_group_title, PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_rpm, fmt_temp};
use crate::widgets::{PowerMood, PowerMoodGauge};

const PROFILE_SPEC: [(Profile, &str, &str, &str); 3] = [
    (
        Profile::Quiet,
        "Quiet",
        "Cool and silent, lowest power",
        "power-profile-power-saver-symbolic",
    ),
    (
        Profile::Balanced,
        "Balanced",
        "Everyday mix of speed and noise",
        "power-profile-balanced-symbolic",
    ),
    (
        Profile::Performance,
        "Performance",
        "Full power, fans work harder",
        "power-profile-performance-symbolic",
    ),
];

const LIMIT_INFO: [(&str, &str, &str); 8] = [
    (
        "ppt_pl1_spl",
        "CPU sustained power",
        "Long-term package limit (PL1)",
    ),
    (
        "ppt_pl2_sppt",
        "CPU boost power",
        "Short-term package limit (PL2)",
    ),
    ("ppt_pl3_fppt", "CPU peak power", "Very short boost limit"),
    ("ppt_apu_sppt", "APU boost power", "Short-term APU limit"),
    (
        "ppt_platform_sppt",
        "Platform boost power",
        "Short-term platform limit",
    ),
    (
        "nv_dynamic_boost",
        "GPU dynamic boost",
        "Extra power shifted from CPU to GPU",
    ),
    (
        "nv_temp_target",
        "GPU temperature target",
        "dGPU throttles above this",
    ),
    ("nv_tgp", "GPU extra TGP", "Added on top of the base TGP"),
];

#[derive(Clone)]
struct LimitRowSpec {
    name: String,
    title: String,
    subtitle: String,
    value: i64,
    min: i64,
    max: i64,
    step: i64,
    default: Option<i64>,
    unit: &'static str,
}

struct LimitControl {
    spec: LimitRowSpec,
    adj: gtk4::Adjustment,
}

fn limit_meta(lim: &PowerLimit) -> (String, String, &'static str) {
    if let Some((_, t, s)) = LIMIT_INFO.iter().find(|(k, _, _)| *k == lim.name) {
        let unit = if lim.name.contains("temp") {
            "°C"
        } else {
            "W"
        };
        ((*t).to_string(), (*s).to_string(), unit)
    } else {
        let title = if lim.display_name.is_empty() {
            lim.name.clone()
        } else {
            lim.display_name.clone()
        };
        let unit = if lim.name.contains("temp") {
            "°C"
        } else {
            "W"
        };
        (title, lim.name.clone(), unit)
    }
}

fn limit_sort_rank(name: &str) -> usize {
    LIMIT_INFO
        .iter()
        .position(|(k, _, _)| *k == name)
        .unwrap_or(LIMIT_INFO.len())
}

fn snap_to_step(value: f64, lo: i64, hi: i64, step: i64) -> i64 {
    let step = step.max(1);
    let offset = ((value - (lo as f64)) / (step as f64)).round() as i64 * step;
    (lo + offset).clamp(lo, hi)
}

fn strip_scale_scroll(scale: &gtk4::Scale) {
    let ctrls = scale.observe_controllers();
    let mut to_remove = Vec::new();
    for idx in 0..ctrls.n_items() {
        if let Some(obj) = ctrls.item(idx) {
            if let Ok(sc) = obj.downcast::<gtk4::EventControllerScroll>() {
                to_remove.push(sc);
            }
        }
    }
    for sc in to_remove {
        scale.remove_controller(&sc);
    }
}

fn explain_unavailable(cap: Option<&CapStatus>, has_raw_limits: bool) -> String {
    if let Some(c) = cap {
        if !c.available && !c.reason.is_empty() {
            let mut chars = c.reason.chars();
            return match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Unavailable.".into(),
            };
        }
    }
    if has_raw_limits {
        "Firmware exposes the limits but no readable values.".into()
    } else {
        "Adjustable CPU/GPU power limits are not exposed by this laptop's firmware.".into()
    }
}

struct UiRefs {
    ctx: PageContext,

    // Profile cards + live strip
    profile_cards: Vec<(Profile, gtk4::ToggleButton, gtk4::Image)>,
    quiet_profile: Cell<bool>,
    pending_profile: Cell<Option<(Profile, std::time::Instant)>>,
    live_strip: gtk4::FlowBox,
    live_temp_pill: gtk4::Label,
    live_power_pill: gtk4::Label,
    live_fan_pill: gtk4::Label,
    live_gov_pill: gtk4::Label,
    policy_exp: adw::ExpanderRow,
    policy_fw_row: adw::ActionRow,
    policy_ppd_row: adw::ActionRow,
    policy_scen_row: adw::ActionRow,
    policy_holds_row: adw::ActionRow,
    last_ppd: RefCell<Option<PpdStatus>>,
    last_asusd_coexistence: RefCell<Option<AsusdCoexistenceWarning>>,
    last_daemon_status: RefCell<Option<DaemonStatus>>,

    // Presets
    scen_group: adw::PreferencesGroup,
    scen_new_lbl: gtk4::Label,
    scen_restore_lbl: gtk4::Label,
    scen_rows: RefCell<Vec<gtk4::Widget>>,
    scen_badges: RefCell<Vec<(String, gtk4::Label)>>,
    scen_render_sig: RefCell<String>,
    active_scenario_id: RefCell<Option<String>>,
    last_caps: RefCell<Option<BTreeMap<Capability, CapStatus>>>,
    daemon_running: Cell<bool>,

    // Game mode
    quiet_gm: Cell<bool>,
    gm_save_btn: gtk4::Button,
    gm_enabled: adw::SwitchRow,
    gm_scenario: adw::ComboRow,
    gm_scenario_ids: RefCell<Vec<String>>,
    gm_enter_spin: adw::SpinRow,
    gm_exit_spin: adw::SpinRow,
    gm_ac: adw::SwitchRow,
    gm_procs: adw::EntryRow,
    gm_overrides_exp: adw::ExpanderRow,
    gm_overrides: RefCell<BTreeMap<String, String>>,
    gm_override_rows: RefCell<Vec<gtk4::Widget>>,
    gm_hint: adw::ActionRow,
    cur_cfg: RefCell<AppConfig>,

    // Power limits & Advanced disclosure
    limits_group: adw::PreferencesGroup,
    limit_rows: RefCell<Vec<gtk4::Widget>>,
    limit_controls: RefCell<Vec<LimitControl>>,
    apply_btn: RefCell<Option<gtk4::Button>>,
    adv_exp: adw::ExpanderRow,
    adv_rows: RefCell<Vec<gtk4::Widget>>,
    last_limits: RefCell<Option<Vec<PowerLimit>>>,
    last_attrs: RefCell<Vec<FirmwareAttribute>>,
    last_pending_reboot: Cell<bool>,
    last_limit_cap: RefCell<Option<CapStatus>>,
    last_cpu_tuning: RefCell<CpuTuningState>,
    quiet_cpu_tuning: Cell<bool>,
    quiet_attrs: Cell<bool>,
    pending_limit_writes: Cell<usize>,
    pending_limit_names: RefCell<BTreeSet<String>>,

    // Telemetry state for temp unit refresh
    last_snap: RefCell<Option<TelemetrySnapshot>>,
    temp_unit: RefCell<String>,
}

pub struct PerformancePage {
    root: adw::PreferencesPage,
    ui: Rc<UiRefs>,
}

impl PerformancePage {
    pub fn new(ctx: PageContext) -> Self {
        // 1. Profile cards + live strip
        let g_prof = adw::PreferencesGroup::new();
        g_prof.set_title("Power profile");
        g_prof.set_description(Some("Sets fan behaviour and firmware power targets."));

        let cards_flow = gtk4::FlowBox::new();
        cards_flow.set_selection_mode(gtk4::SelectionMode::None);
        cards_flow.set_homogeneous(true);
        cards_flow.set_min_children_per_line(1);
        cards_flow.set_max_children_per_line(3);
        cards_flow.set_column_spacing(10);
        cards_flow.set_row_spacing(10);

        let mut profile_cards = Vec::new();
        let mut first_btn: Option<gtk4::ToggleButton> = None;
        for (prof, title, sub, icon) in PROFILE_SPEC {
            let mood = PowerMood::from_profile(Some(prof));
            let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
            let badge = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            badge.add_css_class("card-icon-badge");
            badge.append(&gtk4::Image::from_icon_name(icon));
            top.append(&badge);

            let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            spacer.set_hexpand(true);
            top.append(&spacer);

            top.append(PowerMoodGauge::new(mood).widget());

            let tick = gtk4::Image::from_icon_name("object-select-symbolic");
            tick.add_css_class("card-tick");
            tick.set_opacity(0.0);
            top.append(&tick);
            bx.append(&top);

            let t_lbl = gtk4::Label::new(Some(title));
            t_lbl.add_css_class("card-title");
            t_lbl.set_xalign(0.0);
            t_lbl.set_margin_top(6);
            bx.append(&t_lbl);

            let s_lbl = gtk4::Label::new(Some(sub));
            s_lbl.add_css_class("card-sub");
            s_lbl.set_xalign(0.0);
            s_lbl.set_wrap(true);
            s_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
            bx.append(&s_lbl);

            let btn = gtk4::ToggleButton::new();
            btn.set_child(Some(&bx));
            btn.add_css_class("profile-card");
            btn.add_css_class(mood.css_class());
            if let Some(ref g) = first_btn {
                btn.set_group(Some(g));
            } else {
                first_btn = Some(btn.clone());
            }
            cards_flow.append(&btn);
            if let Some(ch) = btn.parent() {
                ch.set_focusable(false);
            }
            profile_cards.push((prof, btn, tick));
        }
        g_prof.add(&cards_flow);

        let live_strip = gtk4::FlowBox::new();
        live_strip.set_selection_mode(gtk4::SelectionMode::None);
        live_strip.set_homogeneous(false);
        live_strip.set_min_children_per_line(1);
        live_strip.set_max_children_per_line(4);
        live_strip.set_column_spacing(8);
        live_strip.set_row_spacing(6);
        live_strip.set_margin_top(10);
        live_strip.set_visible(false);

        let make_live_pill = |wrap: bool| {
            let lbl = gtk4::Label::new(None);
            lbl.add_css_class("live-pill");
            if !wrap {
                lbl.add_css_class("numeric");
            } else {
                lbl.set_wrap(true);
                lbl.set_wrap_mode(pango::WrapMode::WordChar);
            }
            lbl.set_halign(gtk4::Align::Start);
            live_strip.append(&lbl);
            if let Some(ch) = lbl.parent() {
                ch.set_focusable(false);
                ch.set_visible(false);
            }
            lbl
        };
        let live_temp_pill = make_live_pill(false);
        let live_power_pill = make_live_pill(false);
        let live_fan_pill = make_live_pill(false);
        let live_gov_pill = make_live_pill(true);
        g_prof.add(&live_strip);

        let policy_exp = adw::ExpanderRow::new();
        policy_exp.set_title(&esc("What controls this?"));
        policy_exp.set_subtitle(&esc(
            "Active profile, desktop power mode, and reported holds",
        ));
        policy_exp.set_expanded(false);
        let make_policy_row = |title: &str| {
            let row = adw::ActionRow::new();
            row.set_title(&esc(title));
            row.set_subtitle(&esc("Checking…"));
            row.set_subtitle_lines(0);
            policy_exp.add_row(&row);
            row
        };
        let policy_fw_row = make_policy_row("Firmware profile");
        let policy_ppd_row = make_policy_row("Desktop power mode");
        let policy_scen_row = make_policy_row("Asusius preset & rules");
        let policy_holds_row = make_policy_row("Active power holds");
        g_prof.add(&policy_exp);

        // 2. Power presets list (compact setting-delta rows)
        let scen_group = adw::PreferencesGroup::new();
        scen_group.set_title(&esc("Power presets"));
        scen_group.set_description(Some("Coordinated presets with automatic restore."));
        let make_hdr_btn = |label: &str, icon: &str, tooltip: &str| {
            let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            bx.append(&gtk4::Image::from_icon_name(icon));
            let lbl = gtk4::Label::new(Some(label));
            bx.append(&lbl);
            let btn = gtk4::Button::new();
            btn.set_child(Some(&bx));
            btn.add_css_class("flat");
            btn.set_valign(gtk4::Align::Center);
            btn.set_tooltip_text(Some(tooltip));
            a11y_name(&btn, label);
            (btn, lbl)
        };
        let (new_preset_btn, scen_new_lbl) = make_hdr_btn(
            "New preset",
            "list-add-symbolic",
            "Create a custom coordinated power preset",
        );
        let (restore_btn, scen_restore_lbl) = make_hdr_btn(
            "Restore previous",
            "edit-undo-symbolic",
            "Restore settings saved before the last preset was applied",
        );
        wrap_group_title(&scen_group);
        let scen_hdr_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        scen_hdr_box.append(&new_preset_btn);
        scen_hdr_box.append(&restore_btn);
        scen_group.set_header_suffix(Some(&scen_hdr_box));

        // 3. Game mode
        let gm_group = adw::PreferencesGroup::new();
        gm_group.set_title("Game mode");
        gm_group.set_description(Some(
            "Switch presets when a recognized game process starts.",
        ));
        let gm_save_btn = action_button("Save", "suggested-action", None);
        gm_save_btn.set_visible(false);
        gm_save_btn.set_sensitive(false);
        gm_group.set_header_suffix(Some(&gm_save_btn));

        let gm_enabled = adw::SwitchRow::new();
        gm_enabled.set_title(&esc("Enable Game mode"));

        let gm_scenario = adw::ComboRow::new();
        gm_scenario.set_title(&esc("Target preset"));
        gm_scenario.set_subtitle(&esc("Preset activated when a game is detected"));
        gm_scenario.set_model(Some(&gtk4::StringList::new(&[
            "Quiet Study",
            "Everyday",
            "Docked Max",
        ])));
        gm_scenario.set_selected(2);

        let gm_enter_spin = adw::SpinRow::with_range(0.0, 120.0, 1.0);
        gm_enter_spin.set_title(&esc("Delay after game starts (s)"));
        gm_enter_spin.set_subtitle(&esc("Wait before switching in after game launch"));
        gm_enter_spin.set_value(4.0);

        let gm_exit_spin = adw::SpinRow::with_range(0.0, 120.0, 1.0);
        gm_exit_spin.set_title(&esc("Delay after game closes (s)"));
        gm_exit_spin.set_subtitle(&esc("Wait before restoring previous settings after exit"));
        gm_exit_spin.set_value(4.0);

        let gm_ac = adw::SwitchRow::new();
        gm_ac.set_title(&esc("Require AC power"));
        gm_ac.set_subtitle(&esc("Only activate Game mode when charger is connected"));

        let gm_procs = adw::EntryRow::new();
        gm_procs.set_title(&esc("Custom game processes (comma-separated)"));
        let pick_gm_btn = action_button("Pick…", "flat", Some("list-add-symbolic"));
        pick_gm_btn.set_valign(gtk4::Align::Center);
        a11y_name(&pick_gm_btn, "Pick running or installed app");
        gm_procs.add_suffix(&pick_gm_btn);

        let gm_overrides_exp = adw::ExpanderRow::new();
        gm_overrides_exp.set_title(&esc("Per-game preset overrides"));
        gm_overrides_exp.set_subtitle(&esc(
            "Choose a specific preset when a particular game launches",
        ));
        gm_overrides_exp.set_expanded(false);
        let add_ov_row = adw::ActionRow::new();
        add_ov_row.set_title(&esc("Override preset for a specific game"));
        let add_ov_btn = action_button("Add override", "flat", Some("list-add-symbolic"));
        add_ov_btn.set_valign(gtk4::Align::Center);
        add_ov_row.add_suffix(&add_ov_btn);
        gm_overrides_exp.add_row(&add_ov_row);

        let gm_hint = adw::ActionRow::new();
        gm_hint.set_title(&esc("Automatic detection & rules"));
        gm_hint.set_subtitle(&esc(
            "Matches running game processes, Steam/Proton/Lutris launchers, and custom process names above. Custom automation rules live on the Automation page.",
        ));
        gm_hint.set_subtitle_lines(0);
        let auto_btn = action_button("Rules", "flat", None);
        let nav = Rc::clone(&ctx.navigate);
        auto_btn.connect_clicked(move |_| nav("automation"));
        gm_hint.add_suffix(&auto_btn);

        gm_group.add(&gm_enabled);
        gm_group.add(&gm_scenario);
        gm_group.add(&gm_enter_spin);
        gm_group.add(&gm_exit_spin);
        gm_group.add(&gm_ac);
        gm_group.add(&gm_procs);
        gm_group.add(&gm_overrides_exp);
        gm_group.add(&gm_hint);

        // 4. Power limits (hidden into Advanced disclosure when firmware leaves bounds absent)
        let limits_group = adw::PreferencesGroup::new();
        limits_group.set_title("Power limits");
        limits_group.set_visible(false);

        // 5. Collapsed Advanced disclosure (firmware attributes + unsupported limits)
        let adv_group = adw::PreferencesGroup::new();
        adv_group.set_title("Advanced");
        let adv_exp = adw::ExpanderRow::new();
        adv_exp.set_title(&esc("Power limits & firmware controls"));
        adv_exp.set_expanded(false);
        adv_group.add(&adv_exp);

        let root = prefs_scroll_page(&[&g_prof, &scen_group, &gm_group, &limits_group, &adv_group]);

        let ui = Rc::new(UiRefs {
            ctx,
            profile_cards,
            quiet_profile: Cell::new(false),
            pending_profile: Cell::new(None),
            live_strip,
            live_temp_pill,
            live_power_pill,
            live_fan_pill,
            live_gov_pill,
            policy_exp,
            policy_fw_row,
            policy_ppd_row,
            policy_scen_row,
            policy_holds_row,
            last_ppd: RefCell::new(None),
            last_asusd_coexistence: RefCell::new(None),
            last_daemon_status: RefCell::new(None),
            scen_group,
            scen_new_lbl,
            scen_restore_lbl,
            scen_rows: RefCell::new(Vec::new()),
            scen_badges: RefCell::new(Vec::new()),
            scen_render_sig: RefCell::new(String::new()),
            active_scenario_id: RefCell::new(None),
            last_caps: RefCell::new(None),
            daemon_running: Cell::new(false),
            quiet_gm: Cell::new(false),
            gm_save_btn: gm_save_btn.clone(),
            gm_enabled: gm_enabled.clone(),
            gm_scenario: gm_scenario.clone(),
            gm_scenario_ids: RefCell::new(vec![
                "quiet-study".into(),
                "balanced".into(),
                "docked-max".into(),
            ]),
            gm_enter_spin: gm_enter_spin.clone(),
            gm_exit_spin: gm_exit_spin.clone(),
            gm_ac: gm_ac.clone(),
            gm_procs: gm_procs.clone(),
            gm_overrides_exp: gm_overrides_exp.clone(),
            gm_overrides: RefCell::new(BTreeMap::new()),
            gm_override_rows: RefCell::new(Vec::new()),
            gm_hint,
            cur_cfg: RefCell::new(AppConfig::default()),
            limits_group,
            limit_rows: RefCell::new(Vec::new()),
            limit_controls: RefCell::new(Vec::new()),
            apply_btn: RefCell::new(None),
            adv_exp,
            adv_rows: RefCell::new(Vec::new()),
            last_limits: RefCell::new(None),
            last_attrs: RefCell::new(Vec::new()),
            last_pending_reboot: Cell::new(false),
            last_limit_cap: RefCell::new(None),
            last_cpu_tuning: RefCell::new(CpuTuningState::default()),
            quiet_cpu_tuning: Cell::new(false),
            quiet_attrs: Cell::new(false),
            pending_limit_writes: Cell::new(0),
            pending_limit_names: RefCell::new(BTreeSet::new()),
            last_snap: RefCell::new(None),
            temp_unit: RefCell::new("C".into()),
        });

        // Initialize active profile immediately from sysfs so card #1 isn't flat gray
        if let Ok(initial_prof) = asusius_sys::sysfs::SysfsBackend::from_env().get_profile() {
            ui.quiet_profile.set(true);
            for (prof, btn, _) in &ui.profile_cards {
                if *prof == initial_prof {
                    btn.set_active(true);
                }
            }
            ui.quiet_profile.set(false);
            sync_profile_ticks(&ui);
        }

        // Wire profile cards
        for (prof, btn, _) in &ui.profile_cards {
            let ui_p = Rc::downgrade(&ui);
            let prof_c = *prof;
            btn.connect_toggled(move |b| {
                let Some(u) = ui_p.upgrade() else { return };
                sync_profile_ticks(&u);
                if b.is_active() && !u.quiet_profile.get() {
                    u.pending_profile
                        .set(Some((prof_c, std::time::Instant::now())));
                    u.ctx.hub.send(GuiCommand::SetProfile(prof_c));
                }
            });
        }

        let ui_rst = Rc::downgrade(&ui);
        restore_btn.connect_clicked(move |_| {
            let Some(u) = ui_rst.upgrade() else { return };
            *u.active_scenario_id.borrow_mut() = None;
            sync_scenario_buttons(&u);
            u.ctx.hub.send(GuiCommand::RestoreScenario);
        });
        let ui_new_p = Rc::downgrade(&ui);
        new_preset_btn.connect_clicked(move |_| {
            let Some(u) = ui_new_p.upgrade() else { return };
            let seed = PowerScenario {
                id: String::new(),
                name: String::new(),
                description: String::new(),
                profile: Profile::Balanced,
                cpu_epp: None,
                turbo_boost: None,
                ppt_limits: BTreeMap::new(),
                fan_curve_preset: None,
                kbd_brightness: None,
                charge_limit: None,
                builtin: false,
            };
            open_preset_editor(&u, None, seed);
        });

        // Wire Game mode collapse + dirty-only Save button
        {
            let ui_g = Rc::downgrade(&ui);
            gm_enabled.connect_active_notify(move |_| {
                if let Some(u) = ui_g.upgrade() {
                    sync_game_mode_visibility(&u);
                    sync_gm_dirty(&u);
                }
            });
        }
        {
            let ui_g = Rc::downgrade(&ui);
            gm_scenario.connect_selected_notify(move |_| {
                if let Some(u) = ui_g.upgrade() {
                    sync_gm_dirty(&u);
                }
            });
        }
        {
            let ui_g = Rc::downgrade(&ui);
            gm_enter_spin.connect_value_notify(move |_| {
                if let Some(u) = ui_g.upgrade() {
                    sync_gm_dirty(&u);
                }
            });
        }
        {
            let ui_g = Rc::downgrade(&ui);
            gm_exit_spin.connect_value_notify(move |_| {
                if let Some(u) = ui_g.upgrade() {
                    sync_gm_dirty(&u);
                }
            });
        }
        {
            let ui_g = Rc::downgrade(&ui);
            gm_ac.connect_active_notify(move |_| {
                if let Some(u) = ui_g.upgrade() {
                    sync_gm_dirty(&u);
                }
            });
        }
        {
            let ui_g = Rc::downgrade(&ui);
            gm_procs.connect_changed(move |_| {
                if let Some(u) = ui_g.upgrade() {
                    sync_gm_dirty(&u);
                }
            });
        }
        {
            let ui_p = Rc::downgrade(&ui);
            let gp = gm_procs.downgrade();
            pick_gm_btn.connect_clicked(move |_| {
                let Some(u) = ui_p.upgrade() else { return };
                let gp2 = gp.clone();
                open_app_picker_dialog(&u.ctx, "Add game process or app", move |tok| {
                    if let Some(e) = gp2.upgrade() {
                        e.set_text(&append_csv_token(&e.text(), &tok));
                    }
                });
            });
        }
        {
            let ui_ov = Rc::downgrade(&ui);
            add_ov_btn.connect_clicked(move |_| {
                if let Some(u) = ui_ov.upgrade() {
                    open_game_override_dialog(&u);
                }
            });
        }

        let ui_gm = Rc::downgrade(&ui);
        gm_save_btn.connect_clicked(move |_| {
            let Some(u) = ui_gm.upgrade() else { return };
            let mut cfg = u.cur_cfg.borrow().clone();
            let prev_gm = cfg.game_mode.clone();
            let next_gm = read_gm_form(&u);
            cfg.game_mode = next_gm.clone();
            *u.cur_cfg.borrow_mut() = cfg;
            sync_gm_dirty(&u);
            u.ctx.hub.send(GuiCommand::PatchAppConfig {
                patch: ConfigPatch::SetGameMode {
                    expected: Some(prev_gm),
                    value: next_gm,
                },
                reload_daemon: true,
            });
        });

        rebuild_scenario_rows(&ui);
        sync_game_mode_visibility(&ui);
        sync_gm_dirty(&ui);
        rebuild_limits_and_attrs(&ui);

        Self { root, ui }
    }
}

fn selected_profile(ui: &UiRefs) -> Option<Profile> {
    ui.profile_cards
        .iter()
        .find(|(_, b, _)| b.is_active())
        .map(|(p, _, _)| *p)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerPolicyExplain {
    pub summary: String,
    pub firmware: String,
    pub desktop_ppd: String,
    pub asusius_holders: String,
    pub holds: String,
}

/// Format observed profile ownership, desktop power-profiles-daemon state, and reported holds.
pub fn format_power_policy_summary(
    profile: Option<Profile>,
    ppd: Option<&PpdStatus>,
    daemon: Option<&DaemonStatus>,
) -> PowerPolicyExplain {
    let fw_name = profile.map(|p| match p {
        Profile::Quiet => "Quiet",
        Profile::Balanced => "Balanced",
        Profile::Performance => "Performance",
    });
    let firmware = fw_name.unwrap_or("Unavailable").to_string();

    let desktop_ppd = match ppd {
        Some(st) => {
            let base = st
                .active_profile
                .as_deref()
                .unwrap_or("Unknown")
                .to_string();
            let mut flags = Vec::new();
            if let Some(d) = st.degraded.as_deref() {
                flags.push(format!("degraded: {d}"));
            }
            if let Some(i) = st.inhibited.as_deref() {
                flags.push(format!("inhibited: {i}"));
            }
            if flags.is_empty() {
                base
            } else {
                format!("{base} ({})", flags.join("; "))
            }
        }
        None => "Not running or unavailable".to_string(),
    };

    let mut holder_parts = Vec::new();
    if let Some(st) = daemon {
        if let Some(ref sc_id) = st.active_scenario {
            let owner_txt = match st.active_scenario_owner {
                Some(ScenarioOwner::Manual) => "Manual",
                Some(ScenarioOwner::GameMode) => "Game mode",
                Some(ScenarioOwner::Cli) => "CLI",
                None => "Active",
            };
            holder_parts.push(format!("Preset {sc_id} ({owner_txt})"));
        }
        if let Some(rule_id) = st.automation_holders.get("profile") {
            holder_parts.push(format!("Automation rule {rule_id}"));
        }
    }
    let asusius_holders = if holder_parts.is_empty() {
        "None active".to_string()
    } else {
        holder_parts.join(" · ")
    };

    let holds = match ppd {
        Some(st) if !st.holds.is_empty() => st
            .holds
            .iter()
            .map(|h| {
                let app = if h.application_id.is_empty() {
                    "App"
                } else {
                    h.application_id.as_str()
                };
                if h.reason.is_empty() {
                    format!("{app}: {}", h.profile)
                } else {
                    format!("{app}: {} ({})", h.profile, h.reason)
                }
            })
            .collect::<Vec<_>>()
            .join("; "),
        Some(_) => "None reported".to_string(),
        None => "Unavailable".to_string(),
    };

    let mut sum_bits = vec![format!("Firmware {}", fw_name.unwrap_or("unknown"))];
    if let Some(st) = daemon.and_then(|d| d.active_scenario.as_deref()) {
        sum_bits.push(format!("preset {st}"));
    }
    if let Some(n) = ppd.map(|p| p.holds.len()).filter(|&n| n > 0) {
        sum_bits.push(format!("{n} hold{}", if n == 1 { "" } else { "s" }));
    } else {
        sum_bits.push("no active holds".into());
    }
    PowerPolicyExplain {
        summary: sum_bits.join(" · "),
        firmware,
        desktop_ppd,
        asusius_holders,
        holds,
    }
}

fn sync_policy_explainer(ui: &UiRefs) {
    let prof = selected_profile(ui);
    let ppd = ui.last_ppd.borrow();
    let dmn = ui.last_daemon_status.borrow();
    let coex = ui.last_asusd_coexistence.borrow();
    let mut exp = format_power_policy_summary(prof, ppd.as_ref(), dmn.as_ref());
    if let Some(ref w) = *coex {
        exp.summary.push_str(" · asusd override active");
        if exp.asusius_holders == "None active" {
            exp.asusius_holders = format!(
                "{} — disable in /etc/asusd/asusd.ron to avoid mode/fan fights",
                w.summary()
            );
        } else {
            exp.asusius_holders.push_str(&format!(
                " · {} — disable in /etc/asusd/asusd.ron to avoid mode/fan fights",
                w.summary()
            ));
        }
    }
    ui.policy_exp.set_subtitle(&esc(&exp.summary));
    ui.policy_fw_row.set_subtitle(&esc(&exp.firmware));
    ui.policy_ppd_row.set_subtitle(&esc(&exp.desktop_ppd));
    ui.policy_scen_row.set_subtitle(&esc(&exp.asusius_holders));
    ui.policy_holds_row.set_subtitle(&esc(&exp.holds));
}

fn apply_profile_cards(ui: &UiRefs, parsed: Profile) {
    ui.quiet_profile.set(true);
    for (prof, btn, _) in &ui.profile_cards {
        if *prof == parsed && !btn.is_active() {
            btn.set_active(true);
        }
    }
    ui.quiet_profile.set(false);
    sync_profile_ticks(ui);
    sync_policy_explainer(ui);
}

fn should_ignore_profile_poll(
    pending: Option<(Profile, std::time::Instant)>,
    observed: Profile,
    now: std::time::Instant,
) -> bool {
    match pending {
        Some((want, ts)) if observed != want => {
            now.saturating_duration_since(ts) < std::time::Duration::from_secs(2)
        }
        _ => false,
    }
}

fn sync_profile_ticks(ui: &UiRefs) {
    for (_, btn, tick) in &ui.profile_cards {
        let active = btn.is_active();
        tick.set_opacity(if active { 1.0 } else { 0.0 });
        if active {
            btn.add_css_class("profile-card-active");
        } else {
            btn.remove_css_class("profile-card-active");
        }
    }
}

fn build_ui_scenario_caps(ui: &UiRefs) -> ScenarioCapabilities {
    let caps = ui.last_caps.borrow();
    let avail = |k: Capability| {
        caps.as_ref()
            .and_then(|m| m.get(&k))
            .is_none_or(|s| s.available)
    };
    let available_ppt_limits = ui
        .last_limits
        .borrow()
        .as_ref()
        .map(|lims| {
            lims.iter()
                .filter(|l| l.bounded() && l.current.is_some())
                .map(|l| l.name.clone())
                .collect()
        })
        .unwrap_or_default();
    let tuning = ui.last_cpu_tuning.borrow();
    ScenarioCapabilities {
        profile: avail(Capability::Profile),
        cpu_epp: !tuning.epp_choices.is_empty(),
        turbo_boost: tuning.turbo_boost.is_some(),
        kbd_brightness: avail(Capability::KbdBrightness),
        charge_limit: avail(Capability::BatteryThreshold),
        fan_curve_preset: avail(Capability::FanCurves),
        available_ppt_limits,
        service_running: ui.daemon_running.get(),
    }
}

fn rebuild_scenario_rows(ui: &Rc<UiRefs>) {
    let sc_caps = build_ui_scenario_caps(ui);
    let scenarios = ui.cur_cfg.borrow().all_scenarios();
    let active_id = ui.active_scenario_id.borrow().clone();

    let mut entries = Vec::with_capacity(scenarios.len());
    let mut sig = String::new();
    for sc in scenarios {
        let summary = workflow_card_summary_with_caps(&sc, &sc_caps);
        sig.push_str(&format!(
            "{}|{}|{}|{}\n",
            sc.id, sc.name, sc.builtin, summary
        ));
        entries.push((sc, summary));
    }
    if *ui.scen_render_sig.borrow() == sig && !ui.scen_rows.borrow().is_empty() {
        sync_scenario_buttons(ui);
        return;
    }
    *ui.scen_render_sig.borrow_mut() = sig;

    {
        let mut rows = ui.scen_rows.borrow_mut();
        clear_pref_group_rows(&ui.scen_group, &mut rows);
    }
    ui.scen_badges.borrow_mut().clear();

    let mut rows = ui.scen_rows.borrow_mut();
    let mut badges = ui.scen_badges.borrow_mut();
    for (sc, summary) in entries {
        let mood = PowerMood::from_scenario(&sc.id, Some(sc.profile));
        let r = adw::ActionRow::new();
        r.set_title(&esc(&sc.name));
        r.set_subtitle(&esc(&summary));
        r.set_subtitle_lines(0);
        let badge = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        badge.add_css_class("mood-icon-badge");
        badge.add_css_class(mood.css_class());
        badge.set_valign(gtk4::Align::Center);
        badge.append(&gtk4::Image::from_icon_name(mood.icon_name()));
        r.add_prefix(&badge);

        let gauge = PowerMoodGauge::new(mood);
        gauge.widget().set_margin_end(4);
        r.add_suffix(gauge.widget());

        let active_pill = pill_label("Active", "accent");
        active_pill.set_visible(active_id.as_deref() == Some(sc.id.as_str()));
        r.add_suffix(&active_pill);

        let apply_b = action_button("Apply", "pill-button", None);
        let ui_s = Rc::downgrade(ui);
        let sid_str = sc.id.clone();
        apply_b.connect_clicked(move |_| {
            let Some(u) = ui_s.upgrade() else { return };
            *u.active_scenario_id.borrow_mut() = Some(sid_str.clone());
            sync_scenario_buttons(&u);
            u.ctx.hub.send(GuiCommand::ApplyScenario(sid_str.clone()));
        });
        r.add_suffix(&apply_b);

        let pop = gtk4::Popover::new();
        let pop_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        pop_box.set_margin_top(4);
        pop_box.set_margin_bottom(4);
        pop_box.set_margin_start(4);
        pop_box.set_margin_end(4);

        let dup_btn = action_button("Duplicate", "flat", Some("edit-copy-symbolic"));
        let ui_dup = Rc::downgrade(ui);
        let sc_dup = sc.clone();
        let pop_dup = pop.downgrade();
        dup_btn.connect_clicked(move |_| {
            if let Some(p) = pop_dup.upgrade() {
                p.popdown();
            }
            let Some(u) = ui_dup.upgrade() else { return };
            let mut copy = sc_dup.clone();
            copy.id.clear();
            copy.name = format!("{} Copy", sc_dup.name);
            copy.builtin = false;
            open_preset_editor(&u, None, copy);
        });
        pop_box.append(&dup_btn);

        if !sc.builtin {
            let edit_btn = action_button("Edit", "flat", Some("document-edit-symbolic"));
            let ui_ed = Rc::downgrade(ui);
            let sc_ed = sc.clone();
            let pop_ed = pop.downgrade();
            edit_btn.connect_clicked(move |_| {
                if let Some(p) = pop_ed.upgrade() {
                    p.popdown();
                }
                let Some(u) = ui_ed.upgrade() else { return };
                open_preset_editor(&u, Some(sc_ed.id.clone()), sc_ed.clone());
            });
            pop_box.append(&edit_btn);

            let del_btn = action_button("Delete", "flat", Some("user-trash-symbolic"));
            del_btn.add_css_class("destructive-action");
            let ui_del = Rc::downgrade(ui);
            let del_id = sc.id.clone();
            let del_name = sc.name.clone();
            let pop_del = pop.downgrade();
            del_btn.connect_clicked(move |_| {
                if let Some(p) = pop_del.upgrade() {
                    p.popdown();
                }
                let Some(u) = ui_del.upgrade() else { return };
                let ui_c = Rc::downgrade(&u);
                let sid_c = del_id.clone();
                confirm_dialog(
                    &u.ctx.window,
                    &format!("Delete preset “{del_name}”?"),
                    "Removes this custom preset from your saved configuration.",
                    "Delete",
                    true,
                    move || {
                        let Some(u2) = ui_c.upgrade() else { return };
                        let mut cfg = u2.cur_cfg.borrow().clone();
                        let prev = cfg.scenarios.clone();
                        cfg.scenarios.retain(|s| s.id != sid_c);
                        let next = cfg.scenarios.clone();
                        *u2.cur_cfg.borrow_mut() = cfg;
                        refresh_preset_consumers(&u2);
                        u2.ctx.hub.send(GuiCommand::PatchAppConfig {
                            patch: ConfigPatch::SetScenarios {
                                expected: Some(prev),
                                scenarios: next,
                            },
                            reload_daemon: true,
                        });
                    },
                );
            });
            pop_box.append(&del_btn);
        }

        pop.set_child(Some(&pop_box));
        let menu_btn = gtk4::MenuButton::new();
        menu_btn.set_icon_name("view-more-symbolic");
        menu_btn.add_css_class("flat");
        menu_btn.set_valign(gtk4::Align::Center);
        menu_btn.set_popover(Some(&pop));
        menu_btn.set_tooltip_text(Some("Preset actions"));
        a11y_name(&menu_btn, &format!("Preset actions for {}", sc.name));
        r.add_suffix(&menu_btn);

        badges.push((sc.id, active_pill));
        let w: gtk4::Widget = r.upcast();
        ui.scen_group.add(&w);
        rows.push(w);
    }
}

fn sync_gm_scenario_choices(ui: &UiRefs) {
    let cfg = ui.cur_cfg.borrow().clone();
    let scenarios = cfg.all_scenarios();
    let ids: Vec<String> = scenarios.iter().map(|s| s.id.clone()).collect();
    let names: Vec<String> = scenarios.iter().map(|s| s.name.clone()).collect();
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let cur_selected_id = {
        let cur_idx = ui.gm_scenario.selected() as usize;
        ui.gm_scenario_ids
            .borrow()
            .get(cur_idx)
            .cloned()
            .unwrap_or_else(|| cfg.game_mode.scenario_id.clone())
    };
    let sel_idx = ids
        .iter()
        .position(|id| id == &cur_selected_id)
        .or_else(|| ids.iter().position(|id| id == &cfg.game_mode.scenario_id))
        .unwrap_or(0);
    ui.quiet_gm.set(true);
    ui.gm_scenario
        .set_model(Some(&gtk4::StringList::new(&name_refs)));
    ui.gm_scenario.set_selected(sel_idx as u32);
    *ui.gm_scenario_ids.borrow_mut() = ids;
    ui.quiet_gm.set(false);
}

fn refresh_preset_consumers(ui: &Rc<UiRefs>) {
    rebuild_scenario_rows(ui);
    sync_gm_scenario_choices(ui);
    sync_gm_dirty(ui);
}

fn open_preset_editor(ui: &Rc<UiRefs>, editing_id: Option<String>, seed: PowerScenario) {
    let win = adw::Window::new();
    win.set_title(Some(if editing_id.is_some() {
        "Edit power preset"
    } else {
        "New power preset"
    }));
    win.set_transient_for(Some(&ui.ctx.window));
    win.set_modal(true);
    win.set_default_size(480, 620);

    let bar = adw::HeaderBar::new();
    bar.set_show_end_title_buttons(false);
    bar.set_show_start_title_buttons(false);
    let cancel_btn = action_button("Cancel", "", None);
    let save_btn = action_button("Save preset", "suggested-action", None);
    bar.pack_start(&cancel_btn);
    bar.pack_end(&save_btn);

    let g_meta = adw::PreferencesGroup::new();
    g_meta.set_title("Preset details");
    let name_row = adw::EntryRow::new();
    name_row.set_title("Name");
    name_row.set_text(&seed.name);
    let desc_row = adw::EntryRow::new();
    desc_row.set_title("Description");
    desc_row.set_text(&seed.description);
    g_meta.add(&name_row);
    g_meta.add(&desc_row);

    let g_opts = adw::PreferencesGroup::new();
    g_opts.set_title("Settings to apply");
    let prof_row = adw::ComboRow::new();
    prof_row.set_title("Power profile");
    prof_row.set_model(Some(&gtk4::StringList::new(&[
        "Quiet",
        "Balanced",
        "Performance",
    ])));
    prof_row.set_selected(match seed.profile {
        Profile::Quiet => 0,
        Profile::Balanced => 1,
        Profile::Performance => 2,
    });

    let fan_choices: [Option<&str>; 4] =
        [None, Some("quiet"), Some("balanced"), Some("performance")];
    let fan_row = adw::ComboRow::new();
    fan_row.set_title("Fan curve preset");
    fan_row.set_model(Some(&gtk4::StringList::new(&[
        "Unchanged",
        "Quiet",
        "Balanced",
        "Performance",
    ])));
    fan_row.set_selected(
        seed.fan_curve_preset
            .as_deref()
            .and_then(|v| fan_choices.iter().position(|c| *c == Some(v)))
            .unwrap_or(0) as u32,
    );

    let kbd_choices: [Option<u32>; 5] = [None, Some(0), Some(1), Some(2), Some(3)];
    let kbd_row = adw::ComboRow::new();
    kbd_row.set_title("Keyboard backlight");
    kbd_row.set_model(Some(&gtk4::StringList::new(&[
        "Unchanged",
        "Off",
        "Low",
        "Medium",
        "High",
    ])));
    kbd_row.set_selected(
        seed.kbd_brightness
            .and_then(|v| kbd_choices.iter().position(|c| *c == Some(v)))
            .unwrap_or(0) as u32,
    );

    let lim_exp = adw::ExpanderRow::new();
    lim_exp.set_title("Set battery charge limit");
    lim_exp.set_show_enable_switch(true);
    lim_exp.set_enable_expansion(seed.charge_limit.is_some());
    lim_exp.set_expanded(seed.charge_limit.is_some());
    let lim_spin = adw::SpinRow::with_range(20.0, 100.0, 5.0);
    lim_spin.set_title("Stop charging at (%)");
    lim_spin.set_value(seed.charge_limit.unwrap_or(80) as f64);
    lim_exp.add_row(&lim_spin);

    let boost_choices: [Option<bool>; 3] = [None, Some(true), Some(false)];
    let boost_row = adw::ComboRow::new();
    boost_row.set_title("CPU turbo boost");
    boost_row.set_model(Some(&gtk4::StringList::new(&[
        "Unchanged",
        "Enabled",
        "Disabled",
    ])));
    boost_row.set_selected(
        seed.turbo_boost
            .and_then(|v| boost_choices.iter().position(|c| *c == Some(v)))
            .unwrap_or(0) as u32,
    );

    let epp_choices: [Option<&str>; 5] = [
        None,
        Some("power"),
        Some("balance_power"),
        Some("balance_performance"),
        Some("performance"),
    ];
    let epp_row = adw::ComboRow::new();
    epp_row.set_title("CPU energy preference");
    epp_row.set_model(Some(&gtk4::StringList::new(&[
        "Unchanged",
        "Power saving",
        "Balanced power",
        "Balanced performance",
        "Performance",
    ])));
    epp_row.set_selected(
        seed.cpu_epp
            .as_deref()
            .and_then(|v| epp_choices.iter().position(|c| *c == Some(v)))
            .unwrap_or(0) as u32,
    );

    g_opts.add(&prof_row);
    g_opts.add(&fan_row);
    g_opts.add(&kbd_row);
    g_opts.add(&lim_exp);
    g_opts.add(&boost_row);
    g_opts.add(&epp_row);

    let g_prev = adw::PreferencesGroup::new();
    g_prev.set_title("Hardware compatibility preview");
    let prev_row = adw::ActionRow::new();
    prev_row.set_title("Planned changes on this laptop");
    prev_row.set_subtitle_lines(0);
    g_prev.add(&prev_row);

    let prefs = prefs_scroll_page(&[&g_meta, &g_opts, &g_prev]);
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&bar);
    tv.set_content(Some(&prefs));
    win.set_content(Some(&tv));

    let ppt_keep = seed.ppt_limits.clone();
    let editing_c = editing_id.clone();
    let ui_build = Rc::downgrade(ui);
    let build_draft: Rc<dyn Fn() -> Option<PowerScenario>> = Rc::new(glib::clone!(
        #[weak]
        name_row,
        #[weak]
        desc_row,
        #[weak]
        prof_row,
        #[weak]
        fan_row,
        #[weak]
        kbd_row,
        #[weak]
        lim_exp,
        #[weak]
        lim_spin,
        #[weak]
        boost_row,
        #[weak]
        epp_row,
        #[upgrade_or]
        None,
        move || {
            let u = ui_build.upgrade()?;
            let name = name_row.text().trim().to_string();
            let taken: BTreeSet<String> = u
                .cur_cfg
                .borrow()
                .scenarios
                .iter()
                .map(|s| s.id.clone())
                .collect();
            let id = editing_c
                .clone()
                .unwrap_or_else(|| slugify_scenario_id(&name, &taken));
            let profile = match prof_row.selected() {
                0 => Profile::Quiet,
                2 => Profile::Performance,
                _ => Profile::Balanced,
            };
            Some(PowerScenario {
                id,
                name,
                description: desc_row.text().trim().to_string(),
                profile,
                cpu_epp: epp_choices
                    .get(epp_row.selected() as usize)
                    .copied()
                    .flatten()
                    .map(ToString::to_string),
                turbo_boost: boost_choices
                    .get(boost_row.selected() as usize)
                    .copied()
                    .flatten(),
                ppt_limits: ppt_keep.clone(),
                fan_curve_preset: fan_choices
                    .get(fan_row.selected() as usize)
                    .copied()
                    .flatten()
                    .map(ToString::to_string),
                kbd_brightness: kbd_choices
                    .get(kbd_row.selected() as usize)
                    .copied()
                    .flatten(),
                charge_limit: lim_exp
                    .enables_expansion()
                    .then(|| lim_spin.value().round() as i64),
                builtin: false,
            })
        }
    ));

    let ui_prev = Rc::downgrade(ui);
    let sync_preview = Rc::new(glib::clone!(
        #[strong]
        build_draft,
        #[weak]
        prev_row,
        #[weak]
        save_btn,
        move || {
            let Some(u) = ui_prev.upgrade() else { return };
            let Some(draft) = build_draft() else { return };
            let valid = draft.validate().is_ok();
            save_btn.set_sensitive(valid);
            if !valid {
                prev_row.set_subtitle("Enter a preset name (1–64 characters) to save.");
                return;
            }
            let plan = build_scenario_plan(&draft, &build_ui_scenario_caps(&u));
            let skipped: Vec<&str> = plan
                .steps
                .iter()
                .filter(|s| {
                    matches!(
                        s.status,
                        ScenarioFieldStatus::Unavailable | ScenarioFieldStatus::Skipped
                    )
                })
                .map(|s| s.label.as_str())
                .collect();
            if skipped.is_empty() {
                prev_row.set_subtitle(&esc(&plan.summary_line()));
            } else {
                prev_row.set_subtitle(&esc(&format!(
                    "{} Unavailable here: {}.",
                    plan.summary_line(),
                    skipped.join(", ")
                )));
            }
        }
    ));

    let sp1 = Rc::clone(&sync_preview);
    name_row.connect_changed(move |_| sp1());
    let sp2 = Rc::clone(&sync_preview);
    prof_row.connect_selected_notify(move |_| sp2());
    let sp3 = Rc::clone(&sync_preview);
    fan_row.connect_selected_notify(move |_| sp3());
    let sp4 = Rc::clone(&sync_preview);
    kbd_row.connect_selected_notify(move |_| sp4());
    let sp5 = Rc::clone(&sync_preview);
    lim_exp.connect_enable_expansion_notify(move |_| sp5());
    let sp6 = Rc::clone(&sync_preview);
    lim_spin.connect_value_notify(move |_| sp6());
    let sp7 = Rc::clone(&sync_preview);
    boost_row.connect_selected_notify(move |_| sp7());
    let sp8 = Rc::clone(&sync_preview);
    epp_row.connect_selected_notify(move |_| sp8());

    let win_cancel = win.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(w) = win_cancel.upgrade() {
            w.close();
        }
    });

    let ui_save = Rc::downgrade(ui);
    let win_save = win.downgrade();
    let editing_save = editing_id;
    let build_save = Rc::clone(&build_draft);
    save_btn.connect_clicked(move |_| {
        let Some(u) = ui_save.upgrade() else { return };
        let Some(draft) = build_save() else { return };
        if let Err(e) = draft.validate() {
            (u.ctx.toast)(&e.to_string());
            return;
        }
        let mut cfg = u.cur_cfg.borrow().clone();
        let prev = cfg.scenarios.clone();
        if let Some(ref old_id) = editing_save {
            if let Some(slot) = cfg.scenarios.iter_mut().find(|s| &s.id == old_id) {
                *slot = draft.clone();
            } else {
                cfg.scenarios.push(draft.clone());
            }
        } else {
            cfg.scenarios.push(draft.clone());
        }
        let next = cfg.scenarios.clone();
        *u.cur_cfg.borrow_mut() = cfg;
        refresh_preset_consumers(&u);
        u.ctx.hub.send(GuiCommand::PatchAppConfig {
            patch: ConfigPatch::SetScenarios {
                expected: Some(prev),
                scenarios: next,
            },
            reload_daemon: true,
        });
        (u.ctx.toast)(&format!("Saved preset “{}”", draft.name));
        if let Some(w) = win_save.upgrade() {
            w.close();
        }
    });

    sync_preview();
    win.present();
}

fn sync_scenario_buttons(ui: &UiRefs) {
    let active_id = ui.active_scenario_id.borrow().clone();
    for (sid, pill) in ui.scen_badges.borrow().iter() {
        pill.set_visible(active_id.as_deref() == Some(sid.as_str()));
    }
}

fn sync_game_mode_visibility(ui: &UiRefs) {
    let on = ui.gm_enabled.is_active();
    ui.gm_scenario.set_visible(on);
    ui.gm_enter_spin.set_visible(on);
    ui.gm_exit_spin.set_visible(on);
    ui.gm_ac.set_visible(on);
    ui.gm_procs.set_visible(on);
    ui.gm_overrides_exp.set_visible(on);
    ui.gm_hint.set_visible(on);
}

fn rebuild_gm_override_rows(ui: &Rc<UiRefs>) {
    for w in ui.gm_override_rows.borrow_mut().drain(..) {
        ui.gm_overrides_exp.remove(&w);
    }
    let scenarios = ui.cur_cfg.borrow().all_scenarios();
    let entries: Vec<(String, String)> = ui
        .gm_overrides
        .borrow()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut built: Vec<gtk4::Widget> = Vec::new();
    for (pat, sid) in entries {
        let sc_name = scenarios
            .iter()
            .find(|s| s.id == sid)
            .map_or_else(|| sid.clone(), |s| s.name.clone());
        let row = adw::ActionRow::new();
        row.set_title(&esc(&pat));
        row.set_subtitle(&esc(&format!("Preset · {sc_name}")));
        let rm_btn = gtk4::Button::from_icon_name("user-trash-symbolic");
        rm_btn.add_css_class("flat");
        rm_btn.add_css_class("destructive-action");
        rm_btn.set_valign(gtk4::Align::Center);
        a11y_name(&rm_btn, &format!("Remove override for {pat}"));
        let ui_rm = Rc::downgrade(ui);
        let pat_k = pat.clone();
        rm_btn.connect_clicked(move |_| {
            let Some(u) = ui_rm.upgrade() else { return };
            u.gm_overrides.borrow_mut().remove(&pat_k);
            rebuild_gm_override_rows(&u);
            sync_gm_dirty(&u);
        });
        row.add_suffix(&rm_btn);
        ui.gm_overrides_exp.add_row(&row);
        built.push(row.upcast());
    }
    *ui.gm_override_rows.borrow_mut() = built;
}

fn open_game_override_dialog(ui: &Rc<UiRefs>) {
    let scenarios = ui.cur_cfg.borrow().all_scenarios();
    if scenarios.is_empty() {
        return;
    }
    let win = adw::Window::new();
    win.set_title(Some("Add per-game preset"));
    win.set_transient_for(Some(&ui.ctx.window));
    win.set_modal(true);
    win.set_default_size(420, 260);

    let bar = adw::HeaderBar::new();
    let cancel_btn = action_button("Cancel", "", None);
    let add_btn = action_button("Add override", "suggested-action", None);
    let win_c = win.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(w) = win_c.upgrade() {
            w.close();
        }
    });
    bar.pack_start(&cancel_btn);
    bar.pack_end(&add_btn);

    let g = adw::PreferencesGroup::new();
    let pat_row = adw::EntryRow::new();
    pat_row.set_title("Game executable or desktop id");
    let pick_btn = action_button("Pick…", "flat", Some("list-add-symbolic"));
    pick_btn.set_valign(gtk4::Align::Center);
    a11y_name(&pick_btn, "Pick running or installed game");
    let ctx_p = ui.ctx.clone();
    let pat_p = pat_row.downgrade();
    pick_btn.connect_clicked(move |_| {
        let pat_target = pat_p.clone();
        open_app_picker_dialog(&ctx_p, "Pick game or application", move |tok| {
            if let Some(p) = pat_target.upgrade() {
                p.set_text(&tok);
            }
        });
    });
    pat_row.add_suffix(&pick_btn);

    let sc_names: Vec<&str> = scenarios.iter().map(|s| s.name.as_str()).collect();
    let sc_ids: Vec<String> = scenarios.iter().map(|s| s.id.clone()).collect();
    let sc_combo = adw::ComboRow::new();
    sc_combo.set_title("Preset when running");
    sc_combo.set_model(Some(&gtk4::StringList::new(&sc_names)));
    g.add(&pat_row);
    g.add(&sc_combo);

    let page = prefs_scroll_page(&[&g]);
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&bar);
    tv.set_content(Some(&page));
    win.set_content(Some(&tv));

    let ui_ok = Rc::downgrade(ui);
    let win_ok = win.downgrade();
    let pat_ok = pat_row.downgrade();
    let combo_ok = sc_combo.downgrade();
    add_btn.connect_clicked(move |_| {
        let (Some(p_row), Some(c_row)) = (pat_ok.upgrade(), combo_ok.upgrade()) else {
            return;
        };
        let pat = p_row.text().trim().to_string();
        if pat.is_empty() {
            return;
        }
        let idx = c_row.selected() as usize;
        let Some(sid) = sc_ids.get(idx).cloned() else {
            return;
        };
        if let Some(u) = ui_ok.upgrade() {
            u.gm_overrides.borrow_mut().insert(pat, sid);
            rebuild_gm_override_rows(&u);
            sync_gm_dirty(&u);
        }
        if let Some(w) = win_ok.upgrade() {
            w.close();
        }
    });
    win.present();
}

fn read_gm_form(ui: &UiRefs) -> GameModeConfig {
    let mut gm = ui.cur_cfg.borrow().game_mode.clone();
    gm.enabled = ui.gm_enabled.is_active();
    let sel_idx = ui.gm_scenario.selected() as usize;
    if let Some(sid) = ui.gm_scenario_ids.borrow().get(sel_idx).cloned() {
        gm.scenario_id = sid;
    }
    gm.enter_debounce_s = ui.gm_enter_spin.value().round().clamp(0.0, 120.0) as u64;
    gm.exit_debounce_s = ui.gm_exit_spin.value().round().clamp(0.0, 120.0) as u64;
    gm.require_ac = ui.gm_ac.is_active();
    gm.custom_process_names = ui
        .gm_procs
        .text()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    gm.per_game_scenarios = ui.gm_overrides.borrow().clone();
    gm
}

fn sync_gm_dirty(ui: &UiRefs) {
    if ui.quiet_gm.get() {
        return;
    }
    let dirty = read_gm_form(ui) != ui.cur_cfg.borrow().game_mode;
    ui.gm_save_btn.set_visible(dirty);
    ui.gm_save_btn.set_sensitive(dirty);
}

/// Format a capability-aware scenario summary using the shared ScenarioPlan builder.
pub fn workflow_card_summary_with_caps(sc: &PowerScenario, caps: &ScenarioCapabilities) -> String {
    let plan = build_scenario_plan(sc, caps);
    if plan.profile_only_fallback {
        let prof_lbl = match sc.profile {
            Profile::Quiet => "Quiet",
            Profile::Balanced => "Balanced",
            Profile::Performance => "Performance",
        };
        return format!("Set {prof_lbl} profile only (background service stopped)");
    }
    let mut parts = Vec::new();
    for step in &plan.steps {
        let s = match step.field.as_str() {
            "profile" => format!(
                "{} profile",
                match sc.profile {
                    Profile::Quiet => "Quiet",
                    Profile::Balanced => "Balanced",
                    Profile::Performance => "Performance",
                }
            ),
            "fan_curve_preset" => match step.status {
                ScenarioFieldStatus::Unavailable => "Fan preset unavailable".into(),
                ScenarioFieldStatus::Skipped => "Fan preset skipped".into(),
                _ => match step.requested.as_str() {
                    "quiet" => "Quiet fans".into(),
                    "balanced" => "Balanced fans".into(),
                    "performance" => "Performance fans".into(),
                    other => format!("{other} fans"),
                },
            },
            "turbo_boost" => match step.status {
                ScenarioFieldStatus::Unavailable => "CPU boost unavailable".into(),
                ScenarioFieldStatus::Unchanged => "CPU boost unchanged".into(),
                _ => format!("Turbo boost {}", step.requested),
            },
            "cpu_epp" => {
                let lbl = match step.requested.as_str() {
                    "power" => "Battery priority",
                    "balance_power" => "Efficiency balance",
                    "balance_performance" => "Balanced boost",
                    "performance" => "Max boost",
                    other => other,
                };
                match step.status {
                    ScenarioFieldStatus::Unavailable => format!("{lbl} unavailable"),
                    _ => lbl.into(),
                }
            }
            "kbd_brightness" => match sc.kbd_brightness {
                Some(0) => "Keyboard off".into(),
                Some(1) => "Keyboard low".into(),
                Some(2) => "Keyboard med".into(),
                _ => "Keyboard high".into(),
            },
            "charge_limit" => match step.status {
                ScenarioFieldStatus::Unavailable => "Charge cap unavailable".into(),
                _ => format!("Charge cap {}", step.requested),
            },
            _ => format!("{} {}", step.label, step.requested),
        };
        parts.push(s);
    }
    parts.join(" · ")
}

/// Format a coordinated power & thermal scenario's active adjustments in plain language.
pub fn workflow_card_summary(sc: &PowerScenario) -> String {
    let prof_lbl = match sc.profile {
        Profile::Quiet => "Quiet",
        Profile::Balanced => "Balanced",
        Profile::Performance => "Performance",
    };
    let mut parts = vec![format!("{prof_lbl} profile")];
    if let Some(ref preset) = sc.fan_curve_preset {
        let p = match preset.as_str() {
            "quiet" => "Quiet fans".into(),
            "balanced" => "Balanced fans".into(),
            "performance" => "Performance fans".into(),
            other => format!("{other} fans"),
        };
        parts.push(p);
    }
    match sc.turbo_boost {
        Some(false) => parts.push("Turbo boost off".into()),
        Some(true) | None => {
            if let Some(epp) = sc.cpu_epp.as_deref() {
                let lbl = match epp {
                    "power" => "Battery priority",
                    "balance_power" => "Efficiency balance",
                    "balance_performance" => "Balanced boost",
                    "performance" => "Max boost",
                    other => other,
                };
                parts.push(lbl.into());
            } else if sc.turbo_boost == Some(true) {
                parts.push("Turbo boost on".into());
            }
        }
    }
    if let Some(bri) = sc.kbd_brightness {
        let kb = match bri {
            0 => "Keyboard off",
            1 => "Keyboard low",
            2 => "Keyboard med",
            _ => "Keyboard high",
        };
        parts.push(kb.into());
    }
    if let Some(cap) = sc.charge_limit {
        parts.push(format!("Charge cap {cap}%"));
    }
    parts.join(" · ")
}

fn human_gov_epp(gov: Option<&str>, epp: Option<&str>) -> (String, String) {
    let g_human = match gov {
        Some("powersave") => "Dynamic CPU scaling",
        Some("performance") => "Fixed max scaling",
        Some("schedutil") => "Scheduler scaling",
        Some(other) => other,
        None => "",
    };
    let e_human = match epp {
        Some("power") => Some("battery priority"),
        Some("balance_power") => Some("efficiency balance"),
        Some("balance_performance") => Some("balanced boost"),
        Some("performance") => Some("max boost"),
        Some(other) => Some(other),
        None => None,
    };
    let label = match (g_human.is_empty(), e_human) {
        (false, Some(e)) => format!("{g_human} · {e}"),
        (false, None) => g_human.to_string(),
        (true, Some(e)) => format!("Power bias · {e}"),
        (true, None) => String::new(),
    };
    let tip = match (gov, epp) {
        (Some(g), Some(e)) => format!("Kernel scaling governor: {g} ({e})"),
        (Some(g), None) => format!("Kernel scaling governor: {g}"),
        (None, Some(e)) => format!("Kernel energy_performance_preference: {e}"),
        (None, None) => String::new(),
    };
    (label, tip)
}

fn set_live_pill(pill: &gtk4::Label, text: &str) {
    if text != pill.text().as_str() {
        pill.set_text(text);
    }
    if let Some(p) = pill.parent() {
        p.set_visible(!text.is_empty());
    }
}

fn render_live_strip(ui: &UiRefs) {
    let snap_opt = ui.last_snap.borrow().clone();
    let Some(snap) = snap_opt else {
        return;
    };
    let unit = ui.temp_unit.borrow().clone();
    let temp = snap
        .cpu
        .temp_c
        .filter(|t| t.is_finite())
        .map(|t| format!("CPU {}", fmt_temp(Some(t), &unit)))
        .unwrap_or_default();
    let power = snap
        .cpu
        .package_power_w
        .filter(|w| w.is_finite())
        .map(|w| format!("Package {w:.1} W"))
        .unwrap_or_default();
    let fan_rpm = snap
        .fans
        .cpu_fan_rpm
        .or_else(|| snap.fans.rpms.get("cpu_fan").copied())
        .or_else(|| snap.fans.rpms.values().next().copied());
    let fan_txt = fan_rpm
        .map(|r| format!("Fan {}", fmt_rpm(Some(r))))
        .unwrap_or_default();
    let (gov, gov_tip) = human_gov_epp(snap.cpu.governor.as_deref(), snap.cpu.epp.as_deref());
    set_live_pill(&ui.live_temp_pill, &temp);
    set_live_pill(&ui.live_power_pill, &power);
    set_live_pill(&ui.live_fan_pill, &fan_txt);
    set_live_pill(&ui.live_gov_pill, &gov);
    ui.live_gov_pill
        .set_tooltip_text((!gov_tip.is_empty()).then_some(gov_tip.as_str()));
    ui.live_strip.set_visible(
        !temp.is_empty() || !power.is_empty() || !fan_txt.is_empty() || !gov.is_empty(),
    );
}

fn dirty_limit_changes(ui: &UiRefs) -> Vec<(LimitRowSpec, i64)> {
    let ctrls = ui.limit_controls.borrow();
    let mut out = Vec::new();
    for c in ctrls.iter() {
        let v = snap_to_step(c.adj.value(), c.spec.min, c.spec.max, c.spec.step);
        if v != c.spec.value {
            out.push((c.spec.clone(), v));
        }
    }
    out
}

fn sync_limits_dirty(ui: &UiRefs) {
    let dirty = !dirty_limit_changes(ui).is_empty();
    let btn_opt = ui.apply_btn.borrow().clone();
    if let Some(btn) = btn_opt {
        btn.set_sensitive(dirty);
    }
}

fn epp_display_label(tok: &str) -> &str {
    match tok {
        "default" => "Default",
        "performance" => "Performance",
        "balance_performance" => "Balanced performance",
        "balance_power" => "Balanced power",
        "power" => "Power saving",
        other => other,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttrControlKind {
    Switch,
    Combo(Vec<(String, String)>),
    ReadOnly(String),
}

pub fn classify_attr_control(a: &FirmwareAttribute) -> AttrControlKind {
    let raw_cur = a
        .current
        .as_ref()
        .map(|v| match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| "–".into());
    if !a.writable {
        let lbl = if raw_cur == "–" {
            raw_cur
        } else {
            let human = firmware_attr_value_label(&a.name, &raw_cur);
            if human == raw_cur {
                raw_cur
            } else {
                format!("{human} ({raw_cur})")
            }
        };
        return AttrControlKind::ReadOnly(format!("{lbl} · read-only"));
    }
    let is_binary = a.possible_values.len() == 2
        && a.possible_values.iter().any(|v| v == "0")
        && a.possible_values.iter().any(|v| v == "1");
    if is_binary {
        return AttrControlKind::Switch;
    }
    if a.possible_values.len() >= 2 && a.possible_values.iter().all(|v| v.parse::<i64>().is_ok()) {
        let options = a
            .possible_values
            .iter()
            .map(|v| (v.clone(), firmware_attr_value_label(&a.name, v)))
            .collect();
        return AttrControlKind::Combo(options);
    }
    let lbl = if raw_cur == "–" {
        raw_cur
    } else {
        firmware_attr_value_label(&a.name, &raw_cur)
    };
    AttrControlKind::ReadOnly(lbl)
}

pub fn format_attr_subtitle(a: &FirmwareAttribute) -> String {
    let mut parts = vec![a.name.clone()];
    if a.requires_reboot {
        parts.push("Restart required".into());
    }
    if a.source == "asus-nb-wmi" {
        parts.push("legacy asus-nb-wmi".into());
    }
    parts.join(" · ")
}

fn rebuild_limits_and_attrs(ui: &Rc<UiRefs>) {
    let limits_opt = ui.last_limits.borrow().clone();
    let cap_opt = ui.last_limit_cap.borrow().clone();
    let attrs = ui.last_attrs.borrow().clone();

    {
        let mut rows = ui.limit_rows.borrow_mut();
        clear_pref_group_rows(&ui.limits_group, &mut rows);
    }
    ui.limit_controls.borrow_mut().clear();
    *ui.apply_btn.borrow_mut() = None;
    ui.limits_group.set_header_suffix(gtk4::Widget::NONE);

    {
        let mut arows = ui.adv_rows.borrow_mut();
        for w in arows.drain(..) {
            ui.adv_exp.remove(&w);
        }
    }

    let mut limit_rows: Vec<LimitRowSpec> = Vec::new();
    let cap_disallowed = cap_opt.as_ref().is_some_and(|c| !c.available);
    if !cap_disallowed {
        if let Some(ref lims) = limits_opt {
            for lim in lims {
                if !lim.bounded() {
                    continue;
                }
                let (Some(lo), Some(hi), Some(cur)) = (lim.min, lim.max, lim.current) else {
                    continue;
                };
                let (title, subtitle, unit) = limit_meta(lim);
                limit_rows.push(LimitRowSpec {
                    name: lim.name.clone(),
                    title,
                    subtitle,
                    value: cur,
                    min: lo,
                    max: hi,
                    step: lim.increment.max(1),
                    default: lim.default,
                    unit,
                });
            }
            limit_rows.sort_by_key(|r| limit_sort_rank(&r.name));
        }
    }

    let shown_limit_names: BTreeSet<String> = limit_rows.iter().map(|r| r.name.clone()).collect();

    if limit_rows.is_empty() {
        ui.limits_group.set_visible(false);
        let reason = explain_unavailable(
            cap_opt.as_ref(),
            limits_opt.as_ref().is_some_and(|l| !l.is_empty()),
        );
        let row = adw::ActionRow::new();
        row.set_title(&esc("Power limit controls unavailable"));
        row.set_subtitle(&esc(&reason));
        row.set_subtitle_lines(0);
        row.add_prefix(&gtk4::Image::from_icon_name("security-high-symbolic"));

        let retry = action_button("Retry", "flat", None);
        retry.set_valign(gtk4::Align::Center);
        let hub_r = Rc::clone(&ui.ctx.hub);
        retry.connect_clicked(move |_| {
            hub_r.send(GuiCommand::FetchCapabilities);
            hub_r.send(GuiCommand::FetchPowerAndFirmware);
        });
        row.add_suffix(&retry);

        let w: gtk4::Widget = row.upcast();
        ui.adv_exp.add_row(&w);
        ui.adv_rows.borrow_mut().push(w);
    } else {
        ui.limits_group.set_visible(true);
        ui.limits_group.set_description(Some(
            "Bounds come from the firmware. Changes apply after you confirm.",
        ));

        for lr in limit_rows {
            let row = adw::PreferencesRow::new();
            row.set_activatable(false);
            row.set_title(&esc(&lr.title));

            let body = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            body.set_margin_top(10);
            body.set_margin_bottom(6);
            body.set_margin_start(12);
            body.set_margin_end(12);

            let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
            let texts = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
            texts.set_hexpand(true);
            let t_lbl = gtk4::Label::new(Some(&lr.title));
            t_lbl.set_xalign(0.0);
            t_lbl.set_wrap(true);
            let s_lbl = gtk4::Label::new(Some(&lr.subtitle));
            s_lbl.add_css_class("caption");
            s_lbl.add_css_class("dim-label");
            s_lbl.set_xalign(0.0);
            s_lbl.set_wrap(true);
            texts.append(&t_lbl);
            texts.append(&s_lbl);
            top.append(&texts);

            let val_lbl = gtk4::Label::new(Some(&format!("{} {}", lr.value, lr.unit)));
            val_lbl.add_css_class("scale-value");
            val_lbl.set_xalign(1.0);
            val_lbl.set_valign(gtk4::Align::Center);
            top.append(&val_lbl);

            let adj = gtk4::Adjustment::new(
                lr.value as f64,
                lr.min as f64,
                lr.max as f64,
                lr.step as f64,
                (lr.step * 5) as f64,
                0.0,
            );
            let scale = gtk4::Scale::new(gtk4::Orientation::Horizontal, Some(&adj));
            scale.set_draw_value(false);
            scale.set_hexpand(true);
            strip_scale_scroll(&scale);
            a11y_name(&scale, &lr.title);
            if let Some(def) = lr.default {
                scale.add_mark(def as f64, gtk4::PositionType::Bottom, None);
            }

            let ui_v = Rc::downgrade(ui);
            let val_w = val_lbl.downgrade();
            let lo = lr.min;
            let hi = lr.max;
            let step = lr.step;
            let unit = lr.unit;
            adj.connect_value_changed(move |a| {
                let v = snap_to_step(a.value(), lo, hi, step);
                if (a.value() - (v as f64)).abs() > 0.01 {
                    let a_w = a.downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(a2) = a_w.upgrade() {
                            a2.set_value(v as f64);
                        }
                    });
                }
                if let Some(vl) = val_w.upgrade() {
                    vl.set_text(&format!("{v} {unit}"));
                }
                if let Some(u) = ui_v.upgrade() {
                    sync_limits_dirty(&u);
                }
            });

            body.append(&top);
            body.append(&scale);
            row.set_child(Some(&body));

            let w: gtk4::Widget = row.upcast();
            ui.limits_group.add(&w);
            ui.limit_rows.borrow_mut().push(w);
            ui.limit_controls
                .borrow_mut()
                .push(LimitControl { spec: lr, adj });
        }

        let hdr_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let reset_btn = action_button("Defaults", "flat", None);
        let apply_btn = action_button("Apply…", "suggested-action", None);
        apply_btn.set_sensitive(false);

        let ui_def = Rc::downgrade(ui);
        reset_btn.connect_clicked(move |_| {
            let Some(u) = ui_def.upgrade() else { return };
            let pairs: Vec<(gtk4::Adjustment, f64)> = u
                .limit_controls
                .borrow()
                .iter()
                .filter_map(|c| c.spec.default.map(|d| (c.adj.clone(), d as f64)))
                .collect();
            for (adj, def) in pairs {
                adj.set_value(def);
            }
        });

        let ui_app = Rc::downgrade(ui);
        apply_btn.connect_clicked(move |_| {
            let Some(u) = ui_app.upgrade() else { return };
            let changes = dirty_limit_changes(&u);
            if changes.is_empty() {
                return;
            }
            let mut lines: Vec<String> = changes
                .iter()
                .map(|(lr, v)| format!("{}: {} › {v} {}", lr.title, lr.value, lr.unit))
                .collect();
            lines.push(String::new());
            lines.push(
                "Values stay within the firmware's limits. Higher limits mean more heat.".into(),
            );
            let body = lines.join("\n");
            let ui_confirm = Rc::downgrade(&u);
            confirm_dialog(
                &u.ctx.window,
                "Apply power limits?",
                &body,
                "Apply",
                false,
                move || {
                    let Some(u2) = ui_confirm.upgrade() else {
                        return;
                    };
                    u2.pending_limit_writes.set(changes.len());
                    {
                        let mut names = u2.pending_limit_names.borrow_mut();
                        names.clear();
                        for (lr, _) in &changes {
                            names.insert(lr.name.clone());
                        }
                    }
                    for (lr, v) in &changes {
                        u2.ctx.hub.send(GuiCommand::SetPowerLimit {
                            name: lr.name.clone(),
                            value: *v,
                        });
                    }
                },
            );
        });

        hdr_box.append(&reset_btn);
        hdr_box.append(&apply_btn);
        ui.limits_group.set_header_suffix(Some(&hdr_box));
        *ui.apply_btn.borrow_mut() = Some(apply_btn);
        sync_limits_dirty(ui);
    }

    // Deduplicated firmware attributes (skip ppt_* and any limit already rendered in limits_group,
    // plus panel_overdrive which is on the Display page)
    let mut seen_attr = BTreeSet::new();
    let shown_attrs: Vec<FirmwareAttribute> = attrs
        .into_iter()
        .filter(|a| {
            !a.name.starts_with("ppt_")
                && a.name != "panel_overdrive"
                && !shown_limit_names.contains(&a.name)
                && seen_attr.insert(a.name.clone())
        })
        .collect();

    let mut adv_rows = ui.adv_rows.borrow_mut();
    let mut added_any_adv = false;
    if ui.last_pending_reboot.get() {
        let reb_row = adw::ActionRow::new();
        reb_row.set_title(&esc("Pending firmware reboot"));
        reb_row.set_subtitle(&esc(
            "A firmware attribute change will take effect after you restart.",
        ));
        reb_row.set_subtitle_lines(0);
        reb_row.add_prefix(&gtk4::Image::from_icon_name("system-reboot-symbolic"));
        let w: gtk4::Widget = reb_row.upcast();
        ui.adv_exp.add_row(&w);
        adv_rows.push(w);
        added_any_adv = true;
    }
    let cpu_tuning = ui.last_cpu_tuning.borrow().clone();
    ui.quiet_cpu_tuning.set(true);
    if let Some(turbo_on) = cpu_tuning.turbo_boost {
        let sw = adw::SwitchRow::new();
        sw.set_title(&esc("CPU turbo boost"));
        sw.set_subtitle(&esc(
            "Allow Intel Turbo Boost or AMD Core Performance Boost above base clocks",
        ));
        sw.set_active(turbo_on);
        let ui_w = Rc::downgrade(ui);
        sw.connect_active_notify(move |s| {
            let Some(u) = ui_w.upgrade() else { return };
            if u.quiet_cpu_tuning.get() {
                return;
            }
            u.ctx.hub.send(GuiCommand::SetCpuTurboBoost(s.is_active()));
        });
        let w: gtk4::Widget = sw.upcast();
        ui.adv_exp.add_row(&w);
        adv_rows.push(w);
        added_any_adv = true;
    }
    if !cpu_tuning.epp_choices.is_empty() {
        let choices = cpu_tuning.epp_choices.clone();
        let labels: Vec<&str> = choices.iter().map(|s| epp_display_label(s)).collect();
        let row = adw::ComboRow::new();
        row.set_title(&esc("CPU energy preference (EPP)"));
        row.set_subtitle(&esc(
            "Hints the hardware frequency governor toward speed or efficiency",
        ));
        row.set_model(Some(&gtk4::StringList::new(&labels)));
        let sel_idx = cpu_tuning
            .epp
            .as_deref()
            .and_then(|cur| choices.iter().position(|c| c == cur))
            .unwrap_or(0);
        row.set_selected(sel_idx as u32);
        let ui_w = Rc::downgrade(ui);
        row.connect_selected_notify(move |r| {
            let Some(u) = ui_w.upgrade() else { return };
            if u.quiet_cpu_tuning.get() {
                return;
            }
            if let Some(tok) = choices.get(r.selected() as usize) {
                u.ctx.hub.send(GuiCommand::SetCpuEpp(tok.clone()));
            }
        });
        let w: gtk4::Widget = row.upcast();
        ui.adv_exp.add_row(&w);
        adv_rows.push(w);
        added_any_adv = true;
    }
    ui.quiet_cpu_tuning.set(false);

    if shown_attrs.is_empty() {
        if !added_any_adv && adv_rows.is_empty() {
            let r = adw::ActionRow::new();
            r.set_title(&esc("No toggleable firmware attributes exposed"));
            let w: gtk4::Widget = r.upcast();
            ui.adv_exp.add_row(&w);
            adv_rows.push(w);
        }
        return;
    }

    ui.quiet_attrs.set(true);
    for a in shown_attrs {
        let title = firmware_attr_display_title(&a.name, &a.display_name);
        let subtitle = format_attr_subtitle(&a);
        match classify_attr_control(&a) {
            AttrControlKind::Switch => {
                let sw = adw::SwitchRow::new();
                sw.set_title(&esc(&title));
                sw.set_subtitle(&esc(&subtitle));
                sw.set_subtitle_lines(0);
                let is_on = a
                    .current
                    .as_ref()
                    .and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    })
                    .unwrap_or(0)
                    != 0;
                sw.set_active(is_on);
                let attr_name = a.name.clone();
                let ui_w = Rc::downgrade(ui);
                sw.connect_active_notify(move |s| {
                    let Some(u) = ui_w.upgrade() else { return };
                    if u.quiet_attrs.get() {
                        return;
                    }
                    u.ctx.hub.send(GuiCommand::SetPlatformAttr {
                        name: attr_name.clone(),
                        value: i64::from(s.is_active()),
                    });
                });
                let w: gtk4::Widget = sw.upcast();
                ui.adv_exp.add_row(&w);
                adv_rows.push(w);
            }
            AttrControlKind::Combo(options) => {
                let labels: Vec<&str> = options.iter().map(|(_, lbl)| lbl.as_str()).collect();
                let row = adw::ComboRow::new();
                row.set_title(&esc(&title));
                row.set_subtitle(&esc(&subtitle));
                row.set_subtitle_lines(0);
                row.set_model(Some(&gtk4::StringList::new(&labels)));
                let cur_raw = a
                    .current
                    .as_ref()
                    .map(|v| match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                let sel_idx = options
                    .iter()
                    .position(|(raw, _)| raw == cur_raw.trim())
                    .unwrap_or(0);
                row.set_selected(sel_idx as u32);
                let attr_name = a.name.clone();
                let raw_vals: Vec<String> = options.into_iter().map(|(raw, _)| raw).collect();
                let ui_w = Rc::downgrade(ui);
                row.connect_selected_notify(move |r| {
                    let Some(u) = ui_w.upgrade() else { return };
                    if u.quiet_attrs.get() {
                        return;
                    }
                    if let Some(raw) = raw_vals.get(r.selected() as usize) {
                        if let Ok(val) = raw.parse::<i64>() {
                            u.ctx.hub.send(GuiCommand::SetPlatformAttr {
                                name: attr_name.clone(),
                                value: val,
                            });
                        }
                    }
                });
                let w: gtk4::Widget = row.upcast();
                ui.adv_exp.add_row(&w);
                adv_rows.push(w);
            }
            AttrControlKind::ReadOnly(val_summary) => {
                let r = adw::ActionRow::new();
                r.set_title(&esc(&title));
                r.set_subtitle(&esc(&format!("{subtitle} = {val_summary}")));
                r.set_subtitle_lines(0);
                let w: gtk4::Widget = r.upcast();
                ui.adv_exp.add_row(&w);
                adv_rows.push(w);
            }
        }
    }
    ui.quiet_attrs.set(false);
}

impl PageWidget for PerformancePage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        if let Ok(cur) = asusius_sys::sysfs::SysfsBackend::from_env().get_profile() {
            self.ui.quiet_profile.set(true);
            for (prof, btn, _) in &self.ui.profile_cards {
                if *prof == cur && !btn.is_active() {
                    btn.set_active(true);
                }
            }
            self.ui.quiet_profile.set(false);
            sync_profile_ticks(&self.ui);
        }
        self.ui.ctx.hub.send(GuiCommand::FetchCapabilities);
        self.ui.ctx.hub.send(GuiCommand::FetchPowerAndFirmware);
    }

    fn on_refresh(&mut self) {
        self.on_shown();
    }

    fn on_breakpoint(&mut self, level: u8) {
        let compact = level >= 2;
        self.ui.scen_new_lbl.set_visible(!compact);
        self.ui.scen_restore_lbl.set_visible(!compact);
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        *self.ui.temp_unit.borrow_mut() = unit.to_string();
        render_live_strip(&self.ui);
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        *self.ui.temp_unit.borrow_mut() = temp_unit.to_string();
        *self.ui.last_snap.borrow_mut() = Some(snap.clone());
        render_live_strip(&self.ui);
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        if self.ui.daemon_running.get() != status.running {
            self.ui.daemon_running.set(status.running);
            rebuild_scenario_rows(&self.ui);
        }
        if let Some(ref p_str) = status.profile {
            if let Ok(parsed) = Profile::parse(p_str) {
                let now = std::time::Instant::now();
                let pending = self.ui.pending_profile.get();
                if should_ignore_profile_poll(pending, parsed, now) {
                    // Ignore stale poll while the user's mode switch is in flight.
                } else {
                    if pending.is_some() {
                        self.ui.pending_profile.set(None);
                    }
                    apply_profile_cards(&self.ui, parsed);
                }
            }
        }
        if *self.ui.active_scenario_id.borrow() != status.active_scenario {
            *self.ui.active_scenario_id.borrow_mut() = status.active_scenario.clone();
            sync_scenario_buttons(&self.ui);
        }
        *self.ui.last_daemon_status.borrow_mut() = Some(status.clone());
        sync_policy_explainer(&self.ui);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::CapabilitiesLoaded { caps, .. } => {
                *self.ui.last_caps.borrow_mut() = Some(caps.clone());
                *self.ui.last_limit_cap.borrow_mut() = caps.get(&Capability::PowerLimits).cloned();
                rebuild_scenario_rows(&self.ui);
                rebuild_limits_and_attrs(&self.ui);
            }
            GuiEvent::PowerAndFirmwareLoaded {
                limits,
                attrs,
                pending_reboot,
                cpu_tuning,
                ppd,
                asusd_coexistence,
                config,
            } => {
                self.ui
                    .last_pending_reboot
                    .set(pending_reboot.unwrap_or(false));
                *self.ui.last_cpu_tuning.borrow_mut() = cpu_tuning.clone();
                *self.ui.last_ppd.borrow_mut() = ppd.clone();
                *self.ui.last_asusd_coexistence.borrow_mut() = asusd_coexistence.clone();
                sync_policy_explainer(&self.ui);
                *self.ui.cur_cfg.borrow_mut() = (**config).clone();
                self.ui.quiet_gm.set(true);
                self.ui.gm_enabled.set_active(config.game_mode.enabled);
                self.ui.gm_ac.set_active(config.game_mode.require_ac);
                self.ui
                    .gm_enter_spin
                    .set_value(config.game_mode.enter_debounce_s as f64);
                self.ui
                    .gm_exit_spin
                    .set_value(config.game_mode.exit_debounce_s as f64);
                self.ui
                    .gm_procs
                    .set_text(&config.game_mode.custom_process_names.join(", "));
                *self.ui.gm_overrides.borrow_mut() = config.game_mode.per_game_scenarios.clone();
                rebuild_gm_override_rows(&self.ui);

                let scenarios = config.all_scenarios();
                let ids: Vec<String> = scenarios.iter().map(|s| s.id.clone()).collect();
                let names: Vec<String> = scenarios.iter().map(|s| s.name.clone()).collect();
                let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
                self.ui
                    .gm_scenario
                    .set_model(Some(&gtk4::StringList::new(&name_refs)));
                let sel_idx = ids
                    .iter()
                    .position(|id| id == &config.game_mode.scenario_id)
                    .unwrap_or(0);
                self.ui.gm_scenario.set_selected(sel_idx as u32);
                *self.ui.gm_scenario_ids.borrow_mut() = ids;
                self.ui.quiet_gm.set(false);
                sync_game_mode_visibility(&self.ui);
                sync_gm_dirty(&self.ui);

                rebuild_scenario_rows(&self.ui);

                *self.ui.last_limits.borrow_mut() = Some(limits.clone());
                *self.ui.last_attrs.borrow_mut() = attrs.clone();
                rebuild_limits_and_attrs(&self.ui);
            }
            GuiEvent::ActionOk(msg) => {
                let matched_name = self
                    .ui
                    .pending_limit_names
                    .borrow()
                    .iter()
                    .find(|n| msg.starts_with(&format!("{n} set to ")))
                    .cloned();
                if let Some(name) = matched_name {
                    self.ui.pending_limit_names.borrow_mut().remove(&name);
                    let rem = self.ui.pending_limit_writes.get();
                    if rem > 0 {
                        let next = rem - 1;
                        self.ui.pending_limit_writes.set(next);
                        if next == 0 {
                            self.ui.ctx.hub.send(GuiCommand::FetchPowerAndFirmware);
                        }
                    }
                }
            }
            GuiEvent::IpcPush(ipc_ev) => {
                if matches!(
                    ipc_ev.event,
                    asusius_core::ipc::IpcEventKind::ProfileChanged
                        | asusius_core::ipc::IpcEventKind::ScenarioChanged
                ) {
                    if let Some(parsed) = ipc_ev
                        .data
                        .get("profile")
                        .and_then(|v| v.as_str())
                        .and_then(|s| Profile::parse(s).ok())
                    {
                        let pending = self.ui.pending_profile.get();
                        let accept = match pending {
                            Some((want, ts)) if parsed != want => {
                                ts.elapsed() >= std::time::Duration::from_millis(150)
                            }
                            _ => true,
                        };
                        if accept {
                            self.ui.pending_profile.set(None);
                            apply_profile_cards(&self.ui, parsed);
                        }
                    }
                }
            }
            GuiEvent::ActionErr(_) => {
                if self.ui.pending_profile.take().is_some() {
                    if let Ok(actual) = asusius_sys::sysfs::SysfsBackend::from_env().get_profile() {
                        apply_profile_cards(&self.ui, actual);
                    }
                }
                let rem = self.ui.pending_limit_writes.get();
                if rem > 0 {
                    let next = rem - 1;
                    self.ui.pending_limit_writes.set(next);
                    if next == 0 {
                        self.ui.pending_limit_names.borrow_mut().clear();
                    }
                    self.ui.ctx.hub.send(GuiCommand::FetchPowerAndFirmware);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use asusius_core::models::PpdHold;

    #[test]
    fn format_power_policy_summary_reports_holds_and_holders() {
        let ppd = PpdStatus {
            active_profile: Some("power-saver".into()),
            degraded: Some("high-operating-temperature".into()),
            inhibited: None,
            holds: vec![PpdHold {
                application_id: "org.gnome.Boxes".into(),
                profile: "performance".into(),
                reason: "VM active".into(),
            }],
        };
        let mut holders = BTreeMap::new();
        holders.insert("profile".into(), "ac-rule".into());
        let daemon = DaemonStatus {
            running: true,
            active_scenario: Some("quiet-study".into()),
            active_scenario_owner: Some(ScenarioOwner::Manual),
            automation_holders: holders,
            ..Default::default()
        };
        let exp = format_power_policy_summary(Some(Profile::Quiet), Some(&ppd), Some(&daemon));
        assert!(exp.summary.contains("Firmware Quiet"));
        assert!(exp.summary.contains("preset quiet-study"));
        assert!(exp.summary.contains("1 hold"));
        assert!(exp.desktop_ppd.contains("high-operating-temperature"));
        assert!(exp.asusius_holders.contains("Preset quiet-study (Manual)"));
        assert!(exp.asusius_holders.contains("Automation rule ac-rule"));
        assert!(exp
            .holds
            .contains("org.gnome.Boxes: performance (VM active)"));
    }

    #[test]
    fn should_ignore_profile_poll_suppresses_stale_bounce_until_settled_or_expired() {
        let t0 = std::time::Instant::now();
        // Mismatched poll during 2s window is ignored.
        assert!(should_ignore_profile_poll(
            Some((Profile::Performance, t0)),
            Profile::Balanced,
            t0 + std::time::Duration::from_millis(500)
        ));
        // Matching poll is accepted immediately.
        assert!(!should_ignore_profile_poll(
            Some((Profile::Performance, t0)),
            Profile::Performance,
            t0 + std::time::Duration::from_millis(50)
        ));
        // Stale poll after 2s window expires is accepted.
        assert!(!should_ignore_profile_poll(
            Some((Profile::Performance, t0)),
            Profile::Balanced,
            t0 + std::time::Duration::from_secs(2)
        ));
    }

    #[test]
    fn classify_attr_control_and_subtitle_handle_readonly_multivalue_and_reboot() {
        let mk_attr = |name: &str, vals: &[&str], cur: &str, writable: bool, reboot: bool| {
            FirmwareAttribute {
                name: name.into(),
                attr_type: "enumeration".into(),
                current: Some(serde_json::json!(cur)),
                possible_values: vals.iter().map(|s| (*s).to_string()).collect(),
                display_name: String::new(),
                writable,
                requires_reboot: reboot,
                source: "asus-armoury".into(),
            }
        };

        assert_eq!(
            classify_attr_control(&mk_attr("boot_sound", &["0", "1"], "1", true, false)),
            AttrControlKind::Switch
        );
        assert!(matches!(
            classify_attr_control(&mk_attr("egpu_connected", &["0", "1"], "0", false, false)),
            AttrControlKind::ReadOnly(ref s) if s.contains("read-only")
        ));
        assert!(matches!(
            classify_attr_control(&mk_attr("charge_mode", &["0", "1", "2"], "0", false, false)),
            AttrControlKind::ReadOnly(ref s) if s.contains("Standard (0)") && s.contains("read-only")
        ));
        assert_eq!(
            classify_attr_control(&mk_attr("apu_mem", &["0", "2", "4"], "4", true, true)),
            AttrControlKind::Combo(vec![
                ("0".into(), "Auto (0)".into()),
                ("2".into(), "2 GB".into()),
                ("4".into(), "4 GB".into()),
            ])
        );
        assert_eq!(
            classify_attr_control(&mk_attr(
                "mini_led_mode",
                &["0", "1", "2"],
                "1",
                true,
                false
            )),
            AttrControlKind::Combo(vec![
                ("0".into(), "Mode 0".into()),
                ("1".into(), "Mode 1".into()),
                ("2".into(), "Mode 2".into()),
            ])
        );
        assert_eq!(
            format_attr_subtitle(&mk_attr("gpu_mux_mode", &["0", "1"], "1", true, true)),
            "gpu_mux_mode · Restart required"
        );
        let mut legacy = mk_attr("panel_overdrive", &["0", "1"], "1", true, false);
        legacy.source = "asus-nb-wmi".into();
        assert_eq!(
            format_attr_subtitle(&legacy),
            "panel_overdrive · legacy asus-nb-wmi"
        );
    }
}
