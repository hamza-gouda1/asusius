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
use asusius_core::models::{CapStatus, Capability, FirmwareAttribute, PowerLimit, Profile};
use asusius_core::scenarios::{
    build_scenario_plan, GameModeConfig, PowerScenario, ScenarioCapabilities, ScenarioFieldStatus,
};
use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    a11y_name, action_button, clear_pref_group_rows, confirm_dialog, esc, pill_label,
    prefs_scroll_page, PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_rpm, fmt_temp};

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
    live_strip: gtk4::FlowBox,
    live_temp_pill: gtk4::Label,
    live_power_pill: gtk4::Label,
    live_fan_pill: gtk4::Label,
    live_gov_pill: gtk4::Label,

    // Presets
    scen_group: adw::PreferencesGroup,
    scen_rows: RefCell<Vec<gtk4::Widget>>,
    scen_badges: RefCell<Vec<(String, gtk4::Label)>>,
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
    last_limit_cap: RefCell<Option<CapStatus>>,
    pending_limit_writes: Cell<usize>,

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
            let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
            let badge = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            badge.add_css_class("card-icon-badge");
            badge.append(&gtk4::Image::from_icon_name(icon));
            top.append(&badge);

            let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            spacer.set_hexpand(true);
            top.append(&spacer);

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

        // 2. Power presets list (compact setting-delta rows)
        let scen_group = adw::PreferencesGroup::new();
        scen_group.set_title(&esc("Power presets"));
        scen_group.set_description(Some("Coordinated presets with automatic restore."));
        let restore_btn = action_button("Restore previous", "flat", Some("edit-undo-symbolic"));
        restore_btn.set_valign(gtk4::Align::Center);
        restore_btn.set_tooltip_text(Some(
            "Restore settings saved before the last preset was applied",
        ));
        scen_group.set_header_suffix(Some(&restore_btn));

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
        gm_group.add(&gm_hint);

        // 4. Power limits (hidden into Advanced disclosure when firmware leaves bounds absent)
        let limits_group = adw::PreferencesGroup::new();
        limits_group.set_title("Power limits");
        limits_group.set_visible(false);

        // 5. Collapsed Advanced disclosure (firmware attributes + unsupported limits)
        let adv_group = adw::PreferencesGroup::new();
        adv_group.set_title("Advanced");
        let adv_exp = adw::ExpanderRow::new();
        adv_exp.set_title("Power limits & firmware controls");
        adv_exp.set_expanded(false);
        adv_group.add(&adv_exp);

        let root = prefs_scroll_page(&[&g_prof, &scen_group, &gm_group, &limits_group, &adv_group]);

        let ui = Rc::new(UiRefs {
            ctx,
            profile_cards,
            quiet_profile: Cell::new(false),
            live_strip,
            live_temp_pill,
            live_power_pill,
            live_fan_pill,
            live_gov_pill,
            scen_group,
            scen_rows: RefCell::new(Vec::new()),
            scen_badges: RefCell::new(Vec::new()),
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
            last_limit_cap: RefCell::new(None),
            pending_limit_writes: Cell::new(0),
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
    ScenarioCapabilities {
        profile: avail(Capability::Profile),
        cpu_epp: true,
        turbo_boost: true,
        kbd_brightness: avail(Capability::KbdBrightness),
        charge_limit: avail(Capability::BatteryThreshold),
        fan_curve_preset: avail(Capability::FanCurves),
        available_ppt_limits,
        service_running: ui.daemon_running.get(),
    }
}

fn rebuild_scenario_rows(ui: &Rc<UiRefs>) {
    {
        let mut rows = ui.scen_rows.borrow_mut();
        clear_pref_group_rows(&ui.scen_group, &mut rows);
    }
    ui.scen_badges.borrow_mut().clear();

    let sc_caps = build_ui_scenario_caps(ui);
    let scenarios = ui.cur_cfg.borrow().all_scenarios();
    let active_id = ui.active_scenario_id.borrow().clone();

    let mut rows = ui.scen_rows.borrow_mut();
    let mut badges = ui.scen_badges.borrow_mut();
    for sc in scenarios {
        let icon = match sc.id.as_str() {
            "quiet-study" => "weather-clear-night-symbolic",
            "docked-max" => "power-profile-performance-symbolic",
            _ => "power-profile-balanced-symbolic",
        };
        let r = adw::ActionRow::new();
        r.set_title(&esc(&sc.name));
        r.set_subtitle(&esc(&workflow_card_summary_with_caps(&sc, &sc_caps)));
        r.set_subtitle_lines(0);
        r.add_prefix(&gtk4::Image::from_icon_name(icon));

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

        badges.push((sc.id, active_pill));
        let w: gtk4::Widget = r.upcast();
        ui.scen_group.add(&w);
        rows.push(w);
    }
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
    ui.gm_hint.set_visible(on);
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
        .take(16)
        .collect();

    let mut adv_rows = ui.adv_rows.borrow_mut();
    if shown_attrs.is_empty() {
        if adv_rows.is_empty() {
            let r = adw::ActionRow::new();
            r.set_title(&esc("No toggleable firmware attributes exposed"));
            let w: gtk4::Widget = r.upcast();
            ui.adv_exp.add_row(&w);
            adv_rows.push(w);
        }
        return;
    }

    for a in shown_attrs {
        let is_binary = a.possible_values.len() == 2
            && a.possible_values.contains(&"0".to_string())
            && a.possible_values.contains(&"1".to_string());
        if is_binary {
            let sw = adw::SwitchRow::new();
            let title = if a.display_name.is_empty() {
                &a.name
            } else {
                &a.display_name
            };
            sw.set_title(&esc(title));
            sw.set_subtitle(&esc(&a.name));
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
            let hub_w = Rc::downgrade(&ui.ctx.hub);
            sw.connect_active_notify(move |s| {
                if let Some(hub) = hub_w.upgrade() {
                    hub.send(GuiCommand::SetPlatformAttr {
                        name: attr_name.clone(),
                        value: i64::from(s.is_active()),
                    });
                }
            });
            let w: gtk4::Widget = sw.upcast();
            ui.adv_exp.add_row(&w);
            adv_rows.push(w);
        } else {
            let r = adw::ActionRow::new();
            let title = if a.display_name.is_empty() {
                &a.name
            } else {
                &a.display_name
            };
            r.set_title(&esc(title));
            r.set_subtitle(&esc(&format!(
                "{} = {}",
                a.name,
                a.current
                    .as_ref()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "–".into())
            )));
            let w: gtk4::Widget = r.upcast();
            ui.adv_exp.add_row(&w);
            adv_rows.push(w);
        }
    }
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
                self.ui.quiet_profile.set(true);
                for (prof, btn, _) in &self.ui.profile_cards {
                    if *prof == parsed && !btn.is_active() {
                        btn.set_active(true);
                    }
                }
                self.ui.quiet_profile.set(false);
                sync_profile_ticks(&self.ui);
            }
        }
        if *self.ui.active_scenario_id.borrow() != status.active_scenario {
            *self.ui.active_scenario_id.borrow_mut() = status.active_scenario.clone();
            sync_scenario_buttons(&self.ui);
        }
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
                config,
            } => {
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
            GuiEvent::ActionOk(_) | GuiEvent::ActionErr(_) => {
                let rem = self.ui.pending_limit_writes.get();
                if rem > 0 {
                    let next = rem - 1;
                    self.ui.pending_limit_writes.set(next);
                    if next == 0 {
                        self.ui.ctx.hub.send(GuiCommand::FetchPowerAndFirmware);
                    }
                }
            }
            _ => {}
        }
    }
}
