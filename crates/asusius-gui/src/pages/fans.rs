// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Fan Curves control page: linked CPU/GPU tabs, active-profile auto-follow,
//! interactive 8-point canvas with bounds readout, presets, live RPM/temp pills,
//! batch Apply/Revert/Factory reset with confirmations, and Retry on error.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use asusius_core::models::{FanCurve, FanPoint, Profile};
use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    action_button, confirm_dialog, esc, info_row, pill_label, prefs_scroll_page, set_pill_tone,
    PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_rpm, fmt_temp, pwm_to_pct, FanPreset};
use crate::widgets::{FanCurveCanvas, FAN_CURVE_KEYBOARD_HELP};

const PROFILE_ORDER: [Profile; 3] = [Profile::Quiet, Profile::Balanced, Profile::Performance];

#[derive(Clone)]
struct FanDraft {
    raw_name: String,
    saved_points: [FanPoint; 8],
    saved_enabled: bool,
    draft_points: [FanPoint; 8],
    draft_enabled: bool,
}

impl FanDraft {
    fn from_curve(c: &FanCurve) -> Self {
        let mut pts = FanPreset::Balanced.points();
        if c.points.len() >= 8 {
            pts.copy_from_slice(&c.points[..8]);
        }
        Self {
            raw_name: c.fan.clone(),
            saved_points: pts,
            saved_enabled: c.enabled,
            draft_points: pts,
            draft_enabled: c.enabled,
        }
    }

    fn is_dirty(&self) -> bool {
        self.draft_points != self.saved_points || self.draft_enabled != self.saved_enabled
    }

    fn revert(&mut self) {
        self.draft_points = self.saved_points;
        self.draft_enabled = self.saved_enabled;
    }

    fn commit(&mut self) {
        self.saved_points = self.draft_points;
        self.saved_enabled = self.draft_enabled;
    }

    fn to_curve(&self) -> FanCurve {
        FanCurve {
            fan: self.raw_name.clone(),
            points: self.draft_points.to_vec(),
            enabled: self.draft_enabled,
        }
    }

    fn limits_for(&self, idx: usize) -> (i64, i64) {
        let lo = if idx == 0 {
            20
        } else {
            self.draft_points[idx - 1].temp + 1
        };
        let hi = if idx + 1 >= 8 {
            110
        } else {
            self.draft_points[idx + 1].temp - 1
        };
        (lo, hi)
    }
}

struct FansState {
    profile: Profile,
    active_profile: Option<Profile>,
    follow: bool,
    fan: String,
    drafts: BTreeMap<String, FanDraft>,
    temp_unit: String,
    loaded_once: bool,
}

struct UiRefs {
    ctx: PageContext,
    profile_row: adw::ComboRow,
    enable_row: adw::SwitchRow,
    fan_buttons: BTreeMap<String, gtk4::ToggleButton>,
    frame: gtk4::Box,
    foot: gtk4::Box,
    live_strip: gtk4::FlowBox,
    live_pills: RefCell<BTreeMap<String, gtk4::Label>>,
    mode_pill: gtk4::Label,
    safety_pill: gtk4::Label,
    readout: gtk4::Label,
    canvas: FanCurveCanvas,
    status: adw::ActionRow,
    revert_btn: gtk4::Button,
    apply_btn: gtk4::Button,
    quiet: Cell<bool>,
    state: RefCell<FansState>,
}

pub struct FansPage {
    root: adw::PreferencesPage,
    ui: Rc<UiRefs>,
}

impl FansPage {
    pub fn new(ctx: PageContext) -> Self {
        let init_prof = Profile::Balanced;

        let g_status = adw::PreferencesGroup::new();
        let status = info_row("Fan curves unavailable", "", "dialog-warning-symbolic");
        status.set_visible(false);
        let retry_btn = action_button("Retry", "flat", None);
        retry_btn.set_valign(gtk4::Align::Center);
        status.add_suffix(&retry_btn);
        g_status.add(&status);

        let g_ctrl = adw::PreferencesGroup::new();
        g_ctrl.set_title("Fan curve");
        g_ctrl.set_description(Some("Each profile keeps its own CPU and GPU fan curves"));

        let switcher = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        switcher.set_valign(gtk4::Align::Center);
        switcher.add_css_class("linked");
        let mut fan_buttons = BTreeMap::new();
        let mut first_btn: Option<gtk4::ToggleButton> = None;
        for fan in ["CPU", "GPU"] {
            let b = gtk4::ToggleButton::with_label(fan);
            if let Some(ref f) = first_btn {
                b.set_group(Some(f));
            } else {
                b.set_active(true);
                first_btn = Some(b.clone());
            }
            switcher.append(&b);
            fan_buttons.insert(fan.to_string(), b);
        }
        g_ctrl.set_header_suffix(Some(&switcher));

        let profile_row = adw::ComboRow::new();
        profile_row.set_title("Profile");
        profile_row.set_subtitle("Each profile keeps its own curves");
        profile_row.set_subtitle_lines(0);
        profile_row.set_model(Some(&gtk4::StringList::new(&[
            "Quiet",
            "Balanced",
            "Performance",
        ])));
        let init_idx = PROFILE_ORDER
            .iter()
            .position(|&p| p == init_prof)
            .unwrap_or(1);
        profile_row.set_selected(init_idx as u32);
        profile_row.set_tooltip_text(Some(init_prof.cli_name()));
        g_ctrl.add(&profile_row);

        let enable_row = adw::SwitchRow::new();
        enable_row.set_title("Use custom curve");
        enable_row.set_subtitle("Off: the firmware's automatic curve");
        g_ctrl.add(&enable_row);

        let frame = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        frame.set_margin_top(12);
        frame.add_css_class("curve-frame");

        // Live RPM / temp strip + mode pill inside one wrapping FlowBox so narrow layouts never overflow
        let live_strip = gtk4::FlowBox::new();
        live_strip.set_selection_mode(gtk4::SelectionMode::None);
        live_strip.set_homogeneous(false);
        live_strip.set_min_children_per_line(1);
        live_strip.set_max_children_per_line(4);
        live_strip.set_column_spacing(6);
        live_strip.set_row_spacing(4);
        live_strip.set_margin_start(14);
        live_strip.set_margin_end(14);
        live_strip.set_margin_top(12);
        live_strip.set_hexpand(true);
        let mode_pill = pill_label("Firmware automatic", "dim");
        mode_pill.set_valign(gtk4::Align::Center);
        mode_pill.set_halign(gtk4::Align::Start);
        live_strip.append(&mode_pill);
        if let Some(ch) = mode_pill.parent() {
            ch.set_focusable(false);
        }
        frame.append(&live_strip);

        // Presets bar
        let presets_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        presets_bar.set_margin_start(14);
        presets_bar.set_margin_end(14);
        let presets_lbl = gtk4::Label::new(Some("Presets"));
        presets_lbl.add_css_class("section-caption");
        presets_lbl.set_valign(gtk4::Align::Center);
        presets_bar.append(&presets_lbl);
        let preset_flow = gtk4::FlowBox::new();
        preset_flow.set_selection_mode(gtk4::SelectionMode::None);
        preset_flow.set_homogeneous(false);
        preset_flow.set_min_children_per_line(1);
        preset_flow.set_max_children_per_line(4);
        preset_flow.set_column_spacing(6);
        preset_flow.set_row_spacing(4);
        preset_flow.set_hexpand(true);
        let mut preset_btns = Vec::new();
        for preset in FanPreset::ALL {
            let pb = gtk4::Button::with_label(preset.label());
            pb.add_css_class("preset-chip");
            pb.set_tooltip_text(Some(&format!(
                "Load {} fan curve preset (preview before applying)",
                preset.label()
            )));
            preset_flow.append(&pb);
            if let Some(ch) = pb.parent() {
                ch.set_focusable(false);
            }
            preset_btns.push((preset, pb));
        }
        presets_bar.append(&preset_flow);
        frame.append(&presets_bar);

        let safety_pill = pill_label("", "warn");
        safety_pill.set_halign(gtk4::Align::Start);
        safety_pill.set_wrap(true);
        safety_pill.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        safety_pill.set_xalign(0.0);
        safety_pill.set_margin_start(14);
        safety_pill.set_margin_end(14);
        safety_pill.set_visible(false);
        frame.append(&safety_pill);

        let readout = gtk4::Label::new(Some("Click a point on the curve to edit it"));
        readout.add_css_class("curve-readout");
        readout.add_css_class("numeric");
        readout.set_xalign(0.0);
        readout.set_wrap(true);
        readout.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        readout.set_margin_start(14);
        readout.set_margin_end(14);
        readout.set_margin_top(2);
        frame.append(&readout);

        let ui_slot: Rc<RefCell<std::rc::Weak<UiRefs>>> =
            Rc::new(RefCell::new(std::rc::Weak::new()));
        let ui_chg = Rc::clone(&ui_slot);
        let canvas = FanCurveCanvas::new(move |pts| {
            let Some(u) = ui_chg.borrow().upgrade() else {
                return;
            };
            if u.quiet.get() {
                return;
            }
            {
                let mut st = u.state.borrow_mut();
                let fan_key = st.fan.clone();
                if let Some(d) = st.drafts.get_mut(&fan_key) {
                    d.draft_points = *pts;
                }
            }
            update_dirty_and_readout(&u);
        });
        canvas.widget().set_margin_end(4);
        frame.append(canvas.widget());

        let kb_hint = gtk4::Label::new(Some(FAN_CURVE_KEYBOARD_HELP));
        kb_hint.add_css_class("dim-label");
        kb_hint.add_css_class("caption");
        kb_hint.set_xalign(0.0);
        kb_hint.set_margin_start(14);
        kb_hint.set_margin_end(14);
        kb_hint.set_wrap(true);
        kb_hint.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        frame.append(&kb_hint);

        let foot = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        foot.set_margin_start(10);
        foot.set_margin_end(10);
        foot.set_margin_bottom(10);
        foot.set_halign(gtk4::Align::End);
        let reset_btn = action_button("Factory curve…", "flat", None);
        let revert_btn = action_button("Revert", "flat", None);
        revert_btn.set_sensitive(false);
        let apply_btn = action_button("Apply…", "suggested-action", None);
        apply_btn.set_sensitive(false);
        foot.append(&reset_btn);
        foot.append(&revert_btn);
        foot.append(&apply_btn);
        frame.append(&foot);
        g_ctrl.add(&frame);

        let ui = Rc::new(UiRefs {
            ctx,
            profile_row: profile_row.clone(),
            enable_row: enable_row.clone(),
            fan_buttons: fan_buttons.clone(),
            frame,
            foot,
            live_strip,
            live_pills: RefCell::new(BTreeMap::new()),
            mode_pill,
            safety_pill,
            readout,
            canvas: canvas.clone(),
            status,
            revert_btn: revert_btn.clone(),
            apply_btn: apply_btn.clone(),
            quiet: Cell::new(true),
            state: RefCell::new(FansState {
                profile: init_prof,
                active_profile: Some(init_prof),
                follow: true,
                fan: "CPU".into(),
                drafts: BTreeMap::new(),
                temp_unit: "C".into(),
                loaded_once: false,
            }),
        });

        *ui_slot.borrow_mut() = Rc::downgrade(&ui);

        let ui_sel = Rc::downgrade(&ui);
        canvas.set_on_select(move |_| {
            if let Some(u) = ui_sel.upgrade() {
                update_readout(&u);
            }
        });

        // Wire CPU / GPU toggle buttons
        for (fan, btn) in fan_buttons {
            let ui_f = Rc::downgrade(&ui);
            let fan_c = fan;
            btn.connect_toggled(move |b| {
                if !b.is_active() {
                    return;
                }
                let Some(u) = ui_f.upgrade() else { return };
                {
                    let mut st = u.state.borrow_mut();
                    if st.fan == fan_c {
                        return;
                    }
                    st.fan = fan_c.clone();
                }
                show_active_fan(&u);
                if let Some(tele) = u.ctx.hub.latest_telemetry() {
                    update_live_temp(&u, &tele);
                }
            });
        }

        // Wire Profile ComboRow
        let ui_pr = Rc::downgrade(&ui);
        profile_row.connect_selected_notify(move |dd| {
            let Some(u) = ui_pr.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let p = PROFILE_ORDER
                .get(dd.selected() as usize)
                .copied()
                .unwrap_or(Profile::Balanced);
            {
                let mut st = u.state.borrow_mut();
                st.profile = p;
                st.follow = st.active_profile == Some(p);
            }
            u.profile_row.set_tooltip_text(Some(p.cli_name()));
            u.ctx.hub.send(GuiCommand::FetchFanCurves(p));
        });

        // Wire Use custom curve SwitchRow
        let ui_en = Rc::downgrade(&ui);
        enable_row.connect_active_notify(move |sw| {
            let Some(u) = ui_en.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let on = sw.is_active();
            {
                let mut st = u.state.borrow_mut();
                let fan_key = st.fan.clone();
                if let Some(d) = st.drafts.get_mut(&fan_key) {
                    d.draft_enabled = on;
                }
            }
            u.canvas.set_enabled(on);
            update_dirty_and_readout(&u);
        });

        // Wire Preset buttons
        for (preset, pb) in preset_btns {
            let ui_ps = Rc::downgrade(&ui);
            pb.connect_clicked(move |_| {
                let Some(u) = ui_ps.upgrade() else { return };
                let pts = preset.points();
                let fan_label = {
                    let mut st = u.state.borrow_mut();
                    let fan_key = st.fan.clone();
                    if let Some(d) = st.drafts.get_mut(&fan_key) {
                        d.draft_points = pts;
                        d.draft_enabled = true;
                        Some(fan_key)
                    } else {
                        None
                    }
                };
                if let Some(fan_lbl) = fan_label {
                    u.quiet.set(true);
                    u.enable_row.set_active(true);
                    u.canvas.set_points(pts);
                    u.canvas.set_enabled(true);
                    u.quiet.set(false);
                    update_dirty_and_readout(&u);
                    (u.ctx.toast)(&format!(
                        "Loaded {} preset for {fan_lbl} — click Apply to save",
                        preset.label()
                    ));
                }
            });
        }

        // Wire Retry button
        let ui_rt = Rc::downgrade(&ui);
        retry_btn.connect_clicked(move |_| {
            let Some(u) = ui_rt.upgrade() else { return };
            let p = u.state.borrow().profile;
            u.ctx.hub.send(GuiCommand::FetchFanCurves(p));
        });

        // Wire Revert button
        let ui_rv = Rc::downgrade(&ui);
        revert_btn.connect_clicked(move |_| {
            let Some(u) = ui_rv.upgrade() else { return };
            {
                let mut st = u.state.borrow_mut();
                for d in st.drafts.values_mut() {
                    d.revert();
                }
            }
            show_active_fan(&u);
        });

        // Wire Apply button (batch apply all dirty fans after confirmation)
        let ui_ap = Rc::downgrade(&ui);
        apply_btn.connect_clicked(move |_| {
            let Some(u) = ui_ap.upgrade() else { return };
            let (prof, dirty_curves) = {
                let st = u.state.borrow();
                let curves: Vec<FanCurve> = st
                    .drafts
                    .values()
                    .filter(|d| d.is_dirty())
                    .map(FanDraft::to_curve)
                    .collect();
                (st.profile, curves)
            };
            if dirty_curves.is_empty() {
                return;
            }
            for c in &dirty_curves {
                if let Err(e) = c.validate() {
                    (u.ctx.toast)(&e.to_string());
                    return;
                }
            }
            let names: Vec<&str> = dirty_curves.iter().map(|c| c.fan.as_str()).collect();
            let joined = names.join(" and ");
            let mut warnings = Vec::new();
            for c in &dirty_curves {
                if c.points.len() >= 8 {
                    let mut arr = FanPreset::Balanced.points();
                    arr.copy_from_slice(&c.points[..8]);
                    if let (Some(w), _) = check_curve_safety(&arr, c.enabled) {
                        warnings.push(format!("{} ({w})", c.fan));
                    }
                }
            }
            let warn_note = if warnings.is_empty() {
                String::new()
            } else {
                format!(
                    "\n\nSafety notice: {} — consider raising high-temperature fan points.",
                    warnings.join("; ")
                )
            };
            let body = format!(
                "Writes the {joined} fan curve for the {} profile. A curve that is too low can let the laptop run hot; the firmware still protects itself at its thermal limit.{warn_note}",
                prof.cli_name()
            );
            let ui_go = Rc::downgrade(&u);
            confirm_dialog(
                &u.ctx.window,
                "Apply fan curve?",
                &body,
                "Apply",
                false,
                move || {
                    let Some(u2) = ui_go.upgrade() else { return };
                    for c in &dirty_curves {
                        u2.ctx.hub.send(GuiCommand::SetFanCurve {
                            profile: prof,
                            curve: c.clone(),
                        });
                    }
                    {
                        let mut st = u2.state.borrow_mut();
                        for d in st.drafts.values_mut() {
                            if d.is_dirty() {
                                d.commit();
                            }
                        }
                    }
                    update_dirty_and_readout(&u2);
                },
            );
        });

        // Wire Factory curve… button
        let ui_rs = Rc::downgrade(&ui);
        reset_btn.connect_clicked(move |_| {
            let Some(u) = ui_rs.upgrade() else { return };
            let prof = u.state.borrow().profile;
            let body = format!(
                "Both fans in the {} profile go back to the firmware default curve.",
                prof.cli_name()
            );
            let hub = Rc::clone(&u.ctx.hub);
            confirm_dialog(
                &u.ctx.window,
                "Restore factory curves?",
                &body,
                "Restore",
                true,
                move || {
                    hub.send(GuiCommand::ResetFanCurves(prof));
                },
            );
        });

        ui.quiet.set(false);
        Self {
            root: prefs_scroll_page(&[&g_status, &g_ctrl]),
            ui,
        }
    }
}

impl PageWidget for FansPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn has_unsaved_changes(&self) -> bool {
        self.ui
            .state
            .borrow()
            .drafts
            .values()
            .any(FanDraft::is_dirty)
    }

    fn discard_unsaved_changes(&mut self) {
        {
            let mut st = self.ui.state.borrow_mut();
            for d in st.drafts.values_mut() {
                d.revert();
            }
        }
        show_active_fan(&self.ui);
    }

    fn on_shown(&mut self) {
        let p = self.ui.state.borrow().profile;
        self.ui.ctx.hub.send(GuiCommand::FetchFanCurves(p));
        if let Some(tele) = self.ui.ctx.hub.latest_telemetry() {
            let unit = self.ui.state.borrow().temp_unit.clone();
            self.on_telemetry(&tele, &unit);
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        let narrow = level >= 3;
        self.ui.foot.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui.foot.set_halign(if narrow {
            gtk4::Align::Fill
        } else {
            gtk4::Align::End
        });
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        self.ui.state.borrow_mut().temp_unit = unit.to_string();
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        if let Some(ref p_str) = status.profile {
            if let Ok(prof) = Profile::parse(p_str) {
                maybe_follow_profile(&self.ui, prof);
            }
        }
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        self.ui.state.borrow_mut().temp_unit = temp_unit.to_string();
        update_live_temp(&self.ui, snap);
        update_live_pills(&self.ui, snap, temp_unit);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::FanCurvesLoaded { profile, curves } = ev {
            if *profile != self.ui.state.borrow().profile {
                return;
            }
            match curves {
                Ok(list) => {
                    self.ui.status.set_visible(false);
                    self.ui.frame.set_sensitive(true);
                    self.ui.enable_row.set_sensitive(true);
                    {
                        let mut st = self.ui.state.borrow_mut();
                        st.loaded_once = true;
                        st.drafts.clear();
                        for c in list {
                            let key = c.fan.trim().to_ascii_uppercase();
                            st.drafts.insert(key, FanDraft::from_curve(c));
                        }
                        if !st.drafts.contains_key(&st.fan) {
                            if let Some(first_key) = st.drafts.keys().next().cloned() {
                                st.fan = first_key;
                            }
                        }
                    }
                    let st = self.ui.state.borrow();
                    for (fan, btn) in &self.ui.fan_buttons {
                        btn.set_sensitive(st.drafts.contains_key(fan));
                        if &st.fan == fan && !btn.is_active() {
                            self.ui.quiet.set(true);
                            btn.set_active(true);
                            self.ui.quiet.set(false);
                        }
                    }
                    drop(st);
                    show_active_fan(&self.ui);
                }
                Err(e) => {
                    {
                        let mut st = self.ui.state.borrow_mut();
                        st.drafts.clear();
                        st.loaded_once = true;
                    }
                    self.ui.canvas.set_enabled(false);
                    self.ui.frame.set_sensitive(false);
                    self.ui.enable_row.set_sensitive(false);
                    let (title, msg) = if e.contains("active profile") {
                        (
                            "Only the active profile's curve is readable",
                            "Switch to this profile in the header to edit its curve.",
                        )
                    } else {
                        (
                            "Fan curves unavailable",
                            "Not available right now: the fan curves could not be read. Check that the asusd service is running, then click Retry.",
                        )
                    };
                    self.ui.status.set_title(&esc(title));
                    self.ui.status.set_subtitle(&esc(msg));
                    self.ui.status.set_tooltip_text(Some(e));
                    self.ui.status.set_visible(true);
                    self.ui.safety_pill.set_visible(false);
                    self.ui.readout.set_label("");
                    self.ui.apply_btn.set_sensitive(false);
                    self.ui.revert_btn.set_sensitive(false);
                }
            }
        }
    }
}

fn maybe_follow_profile(ui: &Rc<UiRefs>, prof: Profile) {
    let fetch_prof = {
        let mut st = ui.state.borrow_mut();
        st.active_profile = Some(prof);
        if !st.follow && prof != st.profile {
            return;
        }
        st.follow = true;
        if st.drafts.values().any(FanDraft::is_dirty) {
            return;
        }
        if prof == st.profile && !st.drafts.is_empty() {
            return;
        }
        st.profile = prof;
        Some(prof)
    };
    if let Some(p) = fetch_prof {
        ui.quiet.set(true);
        if let Some(idx) = PROFILE_ORDER.iter().position(|&x| x == p) {
            ui.profile_row.set_selected(idx as u32);
        }
        ui.profile_row.set_tooltip_text(Some(p.cli_name()));
        ui.quiet.set(false);
        if ui.state.borrow().loaded_once {
            ui.ctx.hub.send(GuiCommand::FetchFanCurves(p));
        }
    }
}

fn show_active_fan(ui: &Rc<UiRefs>) {
    let draft_opt = {
        let st = ui.state.borrow();
        st.drafts.get(&st.fan).cloned()
    };
    if let Some(d) = draft_opt {
        ui.quiet.set(true);
        ui.enable_row.set_active(d.draft_enabled);
        ui.canvas.set_points(d.draft_points);
        ui.canvas.set_enabled(d.draft_enabled);
        ui.quiet.set(false);
    }
    update_dirty_and_readout(ui);
}

fn update_dirty_and_readout(ui: &Rc<UiRefs>) {
    let (dirty, any_custom) = {
        let st = ui.state.borrow();
        let dirty = st.drafts.values().any(FanDraft::is_dirty);
        let custom = st.drafts.get(&st.fan).is_some_and(|d| d.draft_enabled);
        (dirty, custom)
    };
    ui.apply_btn.set_sensitive(dirty);
    ui.revert_btn.set_sensitive(dirty);
    if dirty {
        set_pill_tone(&ui.mode_pill, "Unsaved changes", "warn");
    } else if any_custom {
        set_pill_tone(&ui.mode_pill, "Custom curve active", "ok");
    } else {
        set_pill_tone(&ui.mode_pill, "Firmware automatic", "dim");
    }
    update_readout(ui);
}

/// Inspect an 8-point fan curve for potentially unsafe low high-temperature airflow
/// and compute its rounded average fan duty percentage (`0..=100`).
pub fn check_curve_safety(pts: &[FanPoint; 8], enabled: bool) -> (Option<&'static str>, u32) {
    let sum: f64 = pts.iter().map(|p| pwm_to_pct(p.pwm)).sum();
    let avg_pct = (sum / (pts.len() as f64)).round().clamp(0.0, 100.0) as u32;
    if !enabled {
        return (None, avg_pct);
    }
    if pts.iter().any(|p| p.temp >= 90 && pwm_to_pct(p.pwm) < 50.0) {
        return (Some("Low airflow above 90 °C"), avg_pct);
    }
    if pts.iter().any(|p| p.temp >= 80 && pwm_to_pct(p.pwm) < 30.0) {
        return (Some("Low airflow above 80 °C"), avg_pct);
    }
    if pts.iter().all(|p| pwm_to_pct(p.pwm) < 15.0) {
        return (Some("Very quiet curve — watch temps"), avg_pct);
    }
    (None, avg_pct)
}

fn update_readout(ui: &Rc<UiRefs>) {
    let st = ui.state.borrow();
    if let Some(d) = st.drafts.get(&st.fan) {
        let idx = ui.canvas.selected().min(7);
        let (t_lo, t_hi) = d.limits_for(idx);
        let pt = d.draft_points[idx];
        let pct = pwm_to_pct(pt.pwm).round() as i64;
        let (warn_opt, avg_pct) = check_curve_safety(&d.draft_points, d.draft_enabled);
        ui.readout.set_label(&format!(
            "Point {} of 8  ·  bounds {t_lo}–{t_hi} °C  ·  {} °C › {pct}%  ·  Avg {avg_pct}%",
            idx + 1,
            pt.temp
        ));
        if let Some(msg) = warn_opt {
            set_pill_tone(&ui.safety_pill, msg, "warn");
            ui.safety_pill.set_tooltip_text(Some(
                "Thermal safety guardrail: higher duty above 80–90 °C keeps sustained boost cooler. Firmware thermal protection always remains active.",
            ));
            ui.safety_pill.set_visible(true);
        } else {
            ui.safety_pill.set_visible(false);
            ui.safety_pill.set_tooltip_text(None);
        }
    } else {
        ui.safety_pill.set_visible(false);
        ui.readout.set_label("");
    }
}

fn update_live_temp(ui: &Rc<UiRefs>, snap: &TelemetrySnapshot) {
    let is_gpu = ui.state.borrow().fan == "GPU";
    // Never show CPU temperature on the GPU curve while the dGPU is sleeping.
    let live_temp = if is_gpu {
        snap.fans.dgpu_temp_c.or(snap.dgpu.temp_c)
    } else {
        snap.fans.cpu_temp_c.or(snap.cpu.temp_c)
    };
    ui.canvas.set_live_temp(live_temp);
}

fn update_live_pills(ui: &Rc<UiRefs>, snap: &TelemetrySnapshot, temp_unit: &str) {
    let mut pills = ui.live_pills.borrow_mut();
    for (name, &rpm) in &snap.fans.rpms {
        let lbl = pills.entry(name.clone()).or_insert_with(|| {
            let l = gtk4::Label::new(None);
            l.add_css_class("live-pill");
            l.add_css_class("numeric");
            l.set_halign(gtk4::Align::Start);
            l.set_width_chars(12);
            l.set_xalign(0.0);
            ui.live_strip.append(&l);
            if let Some(ch) = l.parent() {
                ch.set_focusable(false);
            }
            l
        });
        let short = name
            .replace('_', " ")
            .replace("fan", "")
            .trim()
            .to_ascii_uppercase();
        let cpu_t = snap.fans.cpu_temp_c.or(snap.cpu.temp_c);
        let gpu_t = snap.fans.dgpu_temp_c.or(snap.dgpu.temp_c);
        let temp_txt = if short.contains("CPU") {
            cpu_t
                .map(|t| format!(" · {}", fmt_temp(Some(t), temp_unit)))
                .unwrap_or_default()
        } else if short.contains("GPU") {
            match gpu_t {
                Some(t) => format!(" · {}", fmt_temp(Some(t), temp_unit)),
                None => " · sleeping".into(),
            }
        } else {
            String::new()
        };
        let txt = format!("{short}: {}{temp_txt}", fmt_rpm(Some(rpm)));
        if lbl.text() != txt {
            lbl.set_text(&txt);
        }
    }
}
