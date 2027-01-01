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
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    a11y_name, action_button, confirm_dialog, esc, info_row, pill_label, prefs_scroll_page,
    set_pill_tone, PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_rpm, fmt_temp, pwm_to_pct, FanPreset};
use crate::widgets::{FanCurveCanvas, FanPresetCurveGlyph, FAN_CURVE_KEYBOARD_HELP};

const PROFILE_ORDER: [Profile; 3] = [Profile::Quiet, Profile::Balanced, Profile::Performance];

#[derive(Clone)]
pub struct FanDraft {
    pub raw_name: String,
    pub verified_points: [FanPoint; 8],
    pub verified_enabled: bool,
    pub draft_points: [FanPoint; 8],
    pub draft_enabled: bool,
    pub draft_revision: u64,
    pub submitted_revision: Option<u64>,
    pub last_error: Option<String>,
}

impl FanDraft {
    pub fn from_curve(c: &FanCurve) -> Self {
        let mut pts = FanPreset::Balanced.points();
        if c.points.len() >= 8 {
            pts.copy_from_slice(&c.points[..8]);
        }
        Self {
            raw_name: c.fan.clone(),
            verified_points: pts,
            verified_enabled: c.enabled,
            draft_points: pts,
            draft_enabled: c.enabled,
            draft_revision: 0,
            submitted_revision: None,
            last_error: None,
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.draft_points != self.verified_points || self.draft_enabled != self.verified_enabled
    }

    pub fn is_submitting(&self) -> bool {
        self.submitted_revision.is_some()
    }

    pub fn revert(&mut self) {
        self.draft_points = self.verified_points;
        self.draft_enabled = self.verified_enabled;
        self.draft_revision = self.draft_revision.saturating_add(1);
        self.submitted_revision = None;
        self.last_error = None;
    }

    pub fn begin_submit(&mut self) -> Option<(u64, FanCurve)> {
        if !self.is_dirty() {
            return None;
        }
        if self.submitted_revision == Some(self.draft_revision) {
            return None;
        }
        self.submitted_revision = Some(self.draft_revision);
        self.last_error = None;
        Some((self.draft_revision, self.to_curve()))
    }

    pub fn on_apply_result(&mut self, revision: u64, result: Result<&FanCurve, &str>) -> bool {
        if self.submitted_revision == Some(revision) {
            self.submitted_revision = None;
        }
        match result {
            Ok(verified) => {
                let mut pts = FanPreset::Balanced.points();
                if verified.points.len() >= 8 {
                    pts.copy_from_slice(&verified.points[..8]);
                }
                self.raw_name = verified.fan.clone();
                self.verified_points = pts;
                self.verified_enabled = verified.enabled;
                self.last_error = None;
                if self.draft_revision == revision {
                    self.draft_points = pts;
                    self.draft_enabled = verified.enabled;
                    true
                } else {
                    false
                }
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                false
            }
        }
    }

    pub fn to_curve(&self) -> FanCurve {
        FanCurve {
            fan: self.raw_name.clone(),
            points: self.draft_points.to_vec(),
            enabled: self.draft_enabled,
        }
    }

    pub fn limits_for(&self, idx: usize) -> (i64, i64) {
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

pub struct FansEditorState {
    pub requested_profile: Profile,
    pub displayed_profile: Option<Profile>,
    pub active_profile: Option<Profile>,
    pub follow: bool,
    pub fan: String,
    pub drafts: BTreeMap<(Profile, String), FanDraft>,
    pub temp_unit: String,
    pub loaded_once: bool,
    pub next_request_id: u64,
    pub pending_request_id: Option<u64>,
    pub loading: bool,
}

impl FansEditorState {
    pub fn new(initial_profile: Profile) -> Self {
        Self {
            requested_profile: initial_profile,
            displayed_profile: None,
            active_profile: Some(initial_profile),
            follow: true,
            fan: "CPU".into(),
            drafts: BTreeMap::new(),
            temp_unit: crate::prefs::load_prefs().temp_unit,
            loaded_once: false,
            next_request_id: 0,
            pending_request_id: None,
            loading: false,
        }
    }

    pub fn begin_fetch(&mut self, target: Profile) -> u64 {
        self.next_request_id = self.next_request_id.saturating_add(1);
        let req_id = self.next_request_id;
        self.requested_profile = target;
        self.follow = self.active_profile == Some(target);
        self.pending_request_id = Some(req_id);
        self.loading = true;
        req_id
    }

    pub fn is_target_locked(&self) -> bool {
        self.loading || self.displayed_profile != Some(self.requested_profile)
    }

    pub fn draft_for(&self, profile: Profile, fan: &str) -> Option<&FanDraft> {
        self.drafts.get(&(profile, fan.to_string()))
    }

    pub fn current_draft(&self) -> Option<&FanDraft> {
        if self.is_target_locked() {
            return None;
        }
        self.draft_for(self.requested_profile, &self.fan)
    }

    pub fn current_draft_mut(&mut self) -> Option<&mut FanDraft> {
        if self.is_target_locked() {
            return None;
        }
        let key = (self.requested_profile, self.fan.clone());
        self.drafts.get_mut(&key)
    }

    pub fn available_fans(&self) -> Vec<String> {
        if self.is_target_locked() {
            return Vec::new();
        }
        self.drafts
            .keys()
            .filter(|(p, _)| *p == self.requested_profile)
            .map(|(_, f)| f.clone())
            .collect()
    }

    pub fn has_dirty_for(&self, profile: Profile) -> bool {
        self.drafts
            .iter()
            .any(|((p, _), d)| *p == profile && d.is_dirty())
    }

    pub fn any_dirty(&self) -> bool {
        self.drafts.values().any(FanDraft::is_dirty)
    }

    pub fn can_apply(&self) -> bool {
        !self.is_target_locked() && self.has_dirty_for(self.requested_profile)
    }

    pub fn dirty_curves_for_apply(&self) -> Vec<FanCurve> {
        if self.is_target_locked() {
            return Vec::new();
        }
        self.drafts
            .iter()
            .filter(|((p, _), d)| *p == self.requested_profile && d.is_dirty())
            .map(|(_, d)| d.to_curve())
            .collect()
    }

    pub fn set_draft_points(&mut self, pts: [FanPoint; 8]) -> bool {
        let Some(d) = self.current_draft_mut() else {
            return false;
        };
        d.draft_points = pts;
        d.draft_revision = d.draft_revision.saturating_add(1);
        d.last_error = None;
        true
    }

    pub fn set_draft_enabled(&mut self, on: bool) -> bool {
        let Some(d) = self.current_draft_mut() else {
            return false;
        };
        d.draft_enabled = on;
        d.draft_revision = d.draft_revision.saturating_add(1);
        d.last_error = None;
        true
    }

    pub fn load_preset(&mut self, preset: FanPreset) -> Option<String> {
        if self.is_target_locked() {
            return None;
        }
        let pts = preset.points();
        let fan_key = self.fan.clone();
        let d = self
            .drafts
            .get_mut(&(self.requested_profile, fan_key.clone()))?;
        d.draft_points = pts;
        d.draft_enabled = true;
        d.draft_revision = d.draft_revision.saturating_add(1);
        d.last_error = None;
        Some(fan_key)
    }

    pub fn begin_submit_dirty(&mut self) -> Vec<(String, u64, FanCurve)> {
        if self.is_target_locked() {
            return Vec::new();
        }
        let target = self.requested_profile;
        let mut out = Vec::new();
        for ((p, fan_key), d) in &mut self.drafts {
            if *p == target {
                if let Some((rev, curve)) = d.begin_submit() {
                    out.push((fan_key.clone(), rev, curve));
                }
            }
        }
        out
    }

    pub fn any_submitting_for(&self, profile: Profile) -> bool {
        self.drafts
            .iter()
            .any(|((p, _), d)| *p == profile && d.is_submitting())
    }

    pub fn on_fan_curve_applied(
        &mut self,
        profile: Profile,
        fan_key: &str,
        revision: u64,
        result: Result<&FanCurve, &str>,
    ) -> Option<bool> {
        let norm = fan_key.trim().to_ascii_uppercase();
        let d = self.drafts.get_mut(&(profile, norm))?;
        let draft_aligned = d.on_apply_result(revision, result);
        if profile == self.requested_profile {
            Some(draft_aligned)
        } else {
            None
        }
    }

    pub fn revert_profile(&mut self, profile: Profile) {
        for ((p, _), d) in &mut self.drafts {
            if *p == profile {
                d.revert();
            }
        }
    }

    pub fn revert_all(&mut self) {
        for d in self.drafts.values_mut() {
            d.revert();
        }
    }

    /// Apply loaded curves only if they match the currently requested `(profile, request_id)`.
    /// Preserves any existing unsaved drafts for this or other profiles.
    pub fn on_curves_loaded(
        &mut self,
        profile: Profile,
        request_id: u64,
        curves: Result<&[FanCurve], &str>,
    ) -> bool {
        if profile != self.requested_profile {
            return false;
        }
        if request_id != 0
            && self
                .pending_request_id
                .is_some_and(|pending| pending != request_id)
        {
            return false;
        }
        self.loading = false;
        self.pending_request_id = None;
        self.loaded_once = true;
        match curves {
            Ok(list) => {
                self.displayed_profile = Some(profile);
                for c in list {
                    let key = c.fan.trim().to_ascii_uppercase();
                    let map_key = (profile, key);
                    if let Some(existing) = self.drafts.get_mut(&map_key) {
                        if existing.is_dirty() || existing.is_submitting() {
                            let fresh = FanDraft::from_curve(c);
                            existing.raw_name = fresh.raw_name;
                            existing.verified_points = fresh.verified_points;
                            existing.verified_enabled = fresh.verified_enabled;
                            continue;
                        }
                    }
                    self.drafts.insert(map_key, FanDraft::from_curve(c));
                }
                if !self.drafts.contains_key(&(profile, self.fan.clone())) {
                    if let Some(first_key) = self
                        .drafts
                        .keys()
                        .find(|(p, _)| *p == profile)
                        .map(|(_, f)| f.clone())
                    {
                        self.fan = first_key;
                    }
                }
            }
            Err(_) => {
                self.displayed_profile = None;
            }
        }
        true
    }
}

struct UiRefs {
    ctx: PageContext,
    toolbar_box: gtk4::Box,
    enable_box: gtk4::Box,
    profile_dd: gtk4::DropDown,
    enable_sw: gtk4::Switch,
    fan_buttons: BTreeMap<String, gtk4::ToggleButton>,
    frame: gtk4::Box,
    foot: gtk4::Box,
    foot_status: gtk4::Label,
    auto_cta: gtk4::Box,
    live_strip: gtk4::FlowBox,
    live_pills: RefCell<BTreeMap<String, gtk4::Label>>,
    mode_pill: gtk4::Label,
    safety_pill: gtk4::Label,
    presets_bar: gtk4::Box,
    point_controls: gtk4::Box,
    spin_box: gtk4::Box,
    point_lbl: gtk4::Label,
    avg_lbl: gtk4::Label,
    t_lbl: gtk4::Label,
    temp_spin: gtk4::SpinButton,
    speed_spin: gtk4::SpinButton,
    canvas: FanCurveCanvas,
    status: adw::ActionRow,
    reset_btn: gtk4::Button,
    revert_btn: gtk4::Button,
    apply_btn: gtk4::Button,
    quiet: Cell<bool>,
    state: RefCell<FansEditorState>,
}

pub struct FansPage {
    root: adw::ToolbarView,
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
        g_ctrl.set_title("Fan curves");
        g_ctrl.set_description(Some("Each profile keeps its own CPU and GPU fan curves."));

        let frame = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        frame.add_css_class("curve-frame");

        // Compact single toolbar: [Profile ▾] [CPU | GPU] ... Custom [Switch]
        let toolbar_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        toolbar_box.set_margin_start(14);
        toolbar_box.set_margin_end(14);
        toolbar_box.set_margin_top(12);

        let profile_dd = gtk4::DropDown::from_strings(&["Quiet", "Balanced", "Performance"]);
        let init_idx = PROFILE_ORDER
            .iter()
            .position(|&p| p == init_prof)
            .unwrap_or(1);
        profile_dd.set_selected(init_idx as u32);
        profile_dd.set_valign(gtk4::Align::Center);
        profile_dd.set_tooltip_text(Some(init_prof.cli_name()));
        a11y_name(&profile_dd, "Profile");
        toolbar_box.append(&profile_dd);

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
        toolbar_box.append(&switcher);

        let tb_spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        tb_spacer.set_hexpand(true);
        toolbar_box.append(&tb_spacer);

        let enable_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        enable_box.set_valign(gtk4::Align::Center);
        let custom_lbl = gtk4::Label::new(Some("Custom"));
        custom_lbl.add_css_class("stat-caption");
        let enable_sw = gtk4::Switch::new();
        enable_sw.set_valign(gtk4::Align::Center);
        enable_sw.set_tooltip_text(Some("Use custom curve (Off uses firmware automatic)"));
        a11y_name(&enable_sw, "Use custom fan curve");
        enable_box.append(&custom_lbl);
        enable_box.append(&enable_sw);
        toolbar_box.append(&enable_box);
        frame.append(&toolbar_box);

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
        live_strip.set_margin_top(2);
        live_strip.set_hexpand(true);
        let mode_pill = pill_label("Firmware automatic", "dim");
        mode_pill.set_valign(gtk4::Align::Center);
        mode_pill.set_halign(gtk4::Align::Start);
        live_strip.append(&mode_pill);
        if let Some(ch) = mode_pill.parent() {
            ch.set_focusable(false);
        }
        frame.append(&live_strip);

        // Firmware automatic CTA
        let auto_cta = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        auto_cta.set_margin_start(14);
        auto_cta.set_margin_end(14);
        let auto_lbl = gtk4::Label::new(Some("Firmware automatic curve is active"));
        auto_lbl.add_css_class("section-caption");
        auto_lbl.set_xalign(0.0);
        auto_lbl.set_hexpand(true);
        auto_lbl.set_wrap(true);
        auto_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        let create_custom_btn = action_button("Create custom curve", "suggested-action", None);
        auto_cta.append(&auto_lbl);
        auto_cta.append(&create_custom_btn);
        auto_cta.set_visible(false);
        frame.append(&auto_cta);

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
            let mood_cls = match preset {
                FanPreset::Silent | FanPreset::Cool => "mood-quiet",
                FanPreset::Balanced => "mood-balanced",
                FanPreset::Turbo => "mood-performance",
            };
            let inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            inner.set_valign(gtk4::Align::Center);
            inner.append(FanPresetCurveGlyph::new(preset).widget());
            inner.append(&gtk4::Label::new(Some(preset.label())));
            let pb = gtk4::Button::new();
            pb.set_child(Some(&inner));
            pb.add_css_class("preset-chip");
            pb.add_css_class(mood_cls);
            pb.set_focus_on_click(false);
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
                if !st.set_draft_points(*pts) {
                    return;
                }
            }
            update_dirty_and_readout(&u);
        });
        canvas.widget().set_margin_end(4);
        frame.append(canvas.widget());

        // Direct numeric controls for selected point
        let point_controls = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        point_controls.set_margin_start(14);
        point_controls.set_margin_end(14);

        let pt_info = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        pt_info.set_hexpand(true);
        pt_info.set_valign(gtk4::Align::Center);
        let point_lbl = gtk4::Label::new(Some("Point 1 of 8"));
        point_lbl.add_css_class("numeric");
        point_lbl.set_xalign(0.0);
        let avg_lbl = gtk4::Label::new(Some("Average duty: –"));
        avg_lbl.add_css_class("dim-label");
        avg_lbl.add_css_class("caption");
        avg_lbl.add_css_class("numeric");
        avg_lbl.set_xalign(0.0);
        pt_info.append(&point_lbl);
        pt_info.append(&avg_lbl);
        point_controls.append(&pt_info);

        let spin_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        spin_box.set_valign(gtk4::Align::Center);
        let temp_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let t_lbl = gtk4::Label::new(Some("Temperature"));
        t_lbl.add_css_class("section-caption");
        let temp_spin = gtk4::SpinButton::with_range(20.0, 110.0, 1.0);
        temp_spin.set_numeric(true);
        temp_spin.set_width_chars(3);
        temp_spin.set_tooltip_text(Some("Selected point temperature (°C)"));
        a11y_name(&temp_spin, "Selected point temperature");
        let t_unit_lbl = gtk4::Label::new(Some("°C"));
        t_unit_lbl.add_css_class("dim-label");
        t_unit_lbl.add_css_class("numeric");
        temp_row.append(&t_lbl);
        temp_row.append(&temp_spin);
        temp_row.append(&t_unit_lbl);

        let speed_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let s_lbl = gtk4::Label::new(Some("Speed"));
        s_lbl.add_css_class("section-caption");
        let speed_spin = gtk4::SpinButton::with_range(0.0, 100.0, 1.0);
        speed_spin.set_increments(1.0, 5.0);
        speed_spin.set_numeric(true);
        speed_spin.set_width_chars(3);
        speed_spin.set_tooltip_text(Some("Selected point fan speed (%)"));
        a11y_name(&speed_spin, "Selected point fan speed");
        let s_unit_lbl = gtk4::Label::new(Some("%"));
        s_unit_lbl.add_css_class("dim-label");
        s_unit_lbl.add_css_class("numeric");
        speed_row.append(&s_lbl);
        speed_row.append(&speed_spin);
        speed_row.append(&s_unit_lbl);

        spin_box.append(&temp_row);
        spin_box.append(&speed_row);
        point_controls.append(&spin_box);
        frame.append(&point_controls);

        let kb_hint = gtk4::Label::new(Some(FAN_CURVE_KEYBOARD_HELP));
        kb_hint.add_css_class("dim-label");
        kb_hint.add_css_class("caption");
        kb_hint.set_xalign(0.0);
        kb_hint.set_margin_start(14);
        kb_hint.set_margin_end(14);
        kb_hint.set_margin_bottom(12);
        kb_hint.set_wrap(true);
        kb_hint.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        frame.append(&kb_hint);
        g_ctrl.add(&frame);

        // Persistent bottom action bar
        let foot = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        foot.add_css_class("updates-action-bar");
        let reset_btn = action_button("Reset fans…", "flat", None);
        reset_btn.set_tooltip_text(Some(
            "Restore both CPU and GPU curves in this profile to firmware defaults",
        ));
        let foot_status = gtk4::Label::new(Some("Saved"));
        foot_status.add_css_class("section-caption");
        foot_status.set_xalign(0.0);
        foot_status.set_hexpand(true);
        foot_status.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let foot_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let revert_btn = action_button("Revert", "flat", None);
        revert_btn.set_sensitive(false);
        let apply_btn = action_button("Apply…", "suggested-action", None);
        apply_btn.set_sensitive(false);
        foot_btns.append(&reset_btn);
        foot_btns.append(&revert_btn);
        foot_btns.append(&apply_btn);
        foot.append(&foot_status);
        foot.append(&foot_btns);

        let ui = Rc::new(UiRefs {
            ctx,
            toolbar_box,
            enable_box,
            profile_dd: profile_dd.clone(),
            enable_sw: enable_sw.clone(),
            fan_buttons: fan_buttons.clone(),
            frame,
            foot: foot.clone(),
            foot_status,
            auto_cta,
            live_strip,
            live_pills: RefCell::new(BTreeMap::new()),
            mode_pill,
            safety_pill,
            presets_bar,
            point_controls,
            spin_box,
            point_lbl,
            avg_lbl,
            t_lbl: t_lbl.clone(),
            temp_spin: temp_spin.clone(),
            speed_spin: speed_spin.clone(),
            canvas: canvas.clone(),
            status,
            reset_btn: reset_btn.clone(),
            revert_btn: revert_btn.clone(),
            apply_btn: apply_btn.clone(),
            quiet: Cell::new(true),
            state: RefCell::new(FansEditorState::new(init_prof)),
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

        // Wire Profile DropDown
        let ui_pr = Rc::downgrade(&ui);
        profile_dd.connect_selected_notify(move |dd| {
            let Some(u) = ui_pr.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let target = PROFILE_ORDER
                .get(dd.selected() as usize)
                .copied()
                .unwrap_or(Profile::Balanced);
            let (cur_req, dirty_on_cur) = {
                let st = u.state.borrow();
                (st.requested_profile, st.has_dirty_for(st.requested_profile))
            };
            if target == cur_req {
                return;
            }
            if dirty_on_cur {
                let dlg = adw::AlertDialog::new(
                    Some("Unsaved fan curve edits"),
                    Some(&format!(
                        "You have unapplied changes for {}. Keep them as a draft or discard before switching to {}?",
                        cur_req.cli_name(),
                        target.cli_name()
                    )),
                );
                dlg.add_response("cancel", "Cancel");
                dlg.add_response("discard", "Discard");
                dlg.add_response("keep", "Keep draft");
                dlg.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
                dlg.set_response_appearance("keep", adw::ResponseAppearance::Suggested);
                dlg.set_default_response(Some("keep"));
                dlg.set_close_response("cancel");
                let ui_d = Rc::downgrade(&u);
                dlg.connect_response(None, move |_, resp| {
                    let Some(u2) = ui_d.upgrade() else { return };
                    match resp {
                        "keep" => start_profile_fetch(&u2, target),
                        "discard" => {
                            u2.state.borrow_mut().revert_profile(cur_req);
                            start_profile_fetch(&u2, target);
                        }
                        _ => {
                            u2.quiet.set(true);
                            if let Some(idx) = PROFILE_ORDER.iter().position(|&x| x == cur_req) {
                                u2.profile_dd.set_selected(idx as u32);
                            }
                            u2.quiet.set(false);
                        }
                    }
                });
                dlg.present(Some(&u.ctx.window));
                return;
            }
            start_profile_fetch(&u, target);
        });

        // Wire Custom Switch & Create custom curve CTA
        let ui_en = Rc::downgrade(&ui);
        enable_sw.connect_state_set(move |_, on| {
            let Some(u) = ui_en.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if u.quiet.get() {
                return glib::Propagation::Proceed;
            }
            if !u.state.borrow_mut().set_draft_enabled(on) {
                return glib::Propagation::Proceed;
            }
            u.canvas.set_enabled(on);
            update_dirty_and_readout(&u);
            glib::Propagation::Proceed
        });

        let ui_cta = Rc::downgrade(&ui);
        create_custom_btn.connect_clicked(move |_| {
            let Some(u) = ui_cta.upgrade() else { return };
            if !u.state.borrow_mut().set_draft_enabled(true) {
                return;
            }
            u.quiet.set(true);
            u.enable_sw.set_active(true);
            u.canvas.set_enabled(true);
            u.quiet.set(false);
            update_dirty_and_readout(&u);
        });

        // Wire Temperature & Speed spinboxes for selected point
        let ui_ts = Rc::downgrade(&ui);
        temp_spin.connect_value_changed(move |sb| {
            let Some(u) = ui_ts.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let idx = u.canvas.selected().min(7);
            let mut pts = u.canvas.points();
            let cur_pwm = pts[idx].pwm;
            let target_t = sb.value().round() as i64;
            crate::viewmodels::clamp_fan_point(&mut pts, idx, target_t, cur_pwm);
            if !u.state.borrow_mut().set_draft_points(pts) {
                return;
            }
            u.quiet.set(true);
            u.canvas.set_points(pts);
            u.quiet.set(false);
            update_dirty_and_readout(&u);
        });

        let ui_ss = Rc::downgrade(&ui);
        speed_spin.connect_value_changed(move |sb| {
            let Some(u) = ui_ss.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let idx = u.canvas.selected().min(7);
            let mut pts = u.canvas.points();
            let cur_temp = pts[idx].temp;
            let target_pwm = ((sb.value() * 255.0) / 100.0).round() as i64;
            crate::viewmodels::clamp_fan_point(&mut pts, idx, cur_temp, target_pwm);
            if !u.state.borrow_mut().set_draft_points(pts) {
                return;
            }
            u.quiet.set(true);
            u.canvas.set_points(pts);
            u.quiet.set(false);
            update_dirty_and_readout(&u);
        });

        // Wire Preset buttons
        for (preset, pb) in preset_btns {
            let ui_ps = Rc::downgrade(&ui);
            pb.connect_clicked(move |_| {
                let Some(u) = ui_ps.upgrade() else { return };
                let pts = preset.points();
                let fan_label = u.state.borrow_mut().load_preset(preset);
                if let Some(fan_lbl) = fan_label {
                    u.quiet.set(true);
                    u.enable_sw.set_active(true);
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
            let p = u.state.borrow().requested_profile;
            start_profile_fetch(&u, p);
        });

        // Wire Revert button
        let ui_rv = Rc::downgrade(&ui);
        revert_btn.connect_clicked(move |_| {
            let Some(u) = ui_rv.upgrade() else { return };
            {
                let mut st = u.state.borrow_mut();
                let p = st.requested_profile;
                st.revert_profile(p);
            }
            show_active_fan(&u);
        });

        // Wire Apply button (batch apply all dirty fans after confirmation)
        let ui_ap = Rc::downgrade(&ui);
        apply_btn.connect_clicked(move |_| {
            let Some(u) = ui_ap.upgrade() else { return };
            let (prof, dirty_curves) = {
                let st = u.state.borrow();
                (st.requested_profile, st.dirty_curves_for_apply())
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
                    let submissions = u2.state.borrow_mut().begin_submit_dirty();
                    for (fan_key, revision, curve) in submissions {
                        u2.ctx.hub.send(GuiCommand::SetFanCurve {
                            profile: prof,
                            fan_key,
                            revision,
                            curve,
                        });
                    }
                    update_dirty_and_readout(&u2);
                },
            );
        });

        // Wire Factory curve… button
        let ui_rs = Rc::downgrade(&ui);
        reset_btn.connect_clicked(move |_| {
            let Some(u) = ui_rs.upgrade() else { return };
            let prof = u.state.borrow().requested_profile;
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
        let scroll = prefs_scroll_page(&[&g_status, &g_ctrl]);
        let root = adw::ToolbarView::new();
        root.set_content(Some(&scroll));
        root.add_bottom_bar(&foot);
        Self { root, ui }
    }
}

impl PageWidget for FansPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn has_unsaved_changes(&self) -> bool {
        self.ui.state.borrow().any_dirty()
    }

    fn discard_unsaved_changes(&mut self) {
        self.ui.state.borrow_mut().revert_all();
        show_active_fan(&self.ui);
    }

    fn on_shown(&mut self) {
        let p = self.ui.state.borrow().requested_profile;
        start_profile_fetch(&self.ui, p);
        if let Some(tele) = self.ui.ctx.hub.latest_telemetry() {
            let unit = self.ui.state.borrow().temp_unit.clone();
            self.on_telemetry(&tele, &unit);
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        let tablet_or_narrow = level >= 1;
        let compact = level >= 2;
        let narrow = level >= 2;
        self.ui.toolbar_box.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui.enable_box.set_halign(if narrow {
            gtk4::Align::Start
        } else {
            gtk4::Align::End
        });
        self.ui.auto_cta.set_orientation(if compact {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui.presets_bar.set_orientation(if compact {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui.point_controls.set_orientation(if tablet_or_narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui.spin_box.set_orientation(if compact {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui
            .t_lbl
            .set_text(if compact { "Temp" } else { "Temperature" });
        self.ui.foot.set_orientation(if compact {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui
            .reset_btn
            .set_label(if compact { "Reset…" } else { "Reset fans…" });
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        self.ui.state.borrow_mut().temp_unit = unit.to_string();
        self.ui.canvas.set_temp_unit(unit);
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
        self.ui.canvas.set_temp_unit(temp_unit);
        update_live_temp(&self.ui, snap);
        update_live_pills(&self.ui, snap, temp_unit);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::FanCurveApplied {
                profile,
                fan_key,
                revision,
                result,
            } => {
                let res_ref = result.as_ref().map_err(String::as_str);
                let aligned = self
                    .ui
                    .state
                    .borrow_mut()
                    .on_fan_curve_applied(*profile, fan_key, *revision, res_ref);
                if let Some(draft_aligned) = aligned {
                    if draft_aligned && self.ui.state.borrow().fan.eq_ignore_ascii_case(fan_key) {
                        show_active_fan(&self.ui);
                    } else {
                        update_dirty_and_readout(&self.ui);
                    }
                }
            }
            GuiEvent::FanCurvesLoaded {
                profile,
                request_id,
                curves,
            } => {
                let accepted = {
                    let mut st = self.ui.state.borrow_mut();
                    st.on_curves_loaded(
                        *profile,
                        *request_id,
                        curves.as_deref().map_err(String::as_str),
                    )
                };
                if !accepted {
                    return;
                }
                match curves {
                    Ok(_) => {
                        self.ui.status.set_visible(false);
                        self.ui.frame.set_sensitive(true);
                        self.ui.presets_bar.set_sensitive(true);
                        self.ui.point_controls.set_sensitive(true);
                        self.ui.enable_sw.set_sensitive(true);
                        let st = self.ui.state.borrow();
                        let cur_prof = st.requested_profile;
                        for (fan, btn) in &self.ui.fan_buttons {
                            btn.set_sensitive(st.draft_for(cur_prof, fan).is_some());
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
                        // Keep toolbar_box (profile_dd) sensitive so the user can switch profiles!
                        self.ui.canvas.set_enabled(false);
                        self.ui.frame.set_sensitive(true);
                        self.ui.presets_bar.set_sensitive(false);
                        self.ui.point_controls.set_sensitive(false);
                        self.ui.enable_sw.set_sensitive(false);
                        for btn in self.ui.fan_buttons.values() {
                            btn.set_sensitive(false);
                        }
                        self.ui.auto_cta.set_visible(false);
                        self.ui.temp_spin.set_sensitive(false);
                        self.ui.speed_spin.set_sensitive(false);
                        let (title, msg) = if e.contains("active profile") {
                            (
                                "Only the active profile's curve is readable",
                                "Switch to this profile in the header to edit its curve.",
                            )
                        } else {
                            (
                                "Fan curves unavailable",
                                "Not available right now: asus_custom_fan_curve hwmon could not be read (optional asusd fallback unavailable). Click Retry.",
                            )
                        };
                        self.ui.status.set_title(&esc(title));
                        self.ui.status.set_subtitle(&esc(msg));
                        self.ui.status.set_tooltip_text(Some(e));
                        self.ui.status.set_visible(true);
                        self.ui.safety_pill.set_visible(false);
                        self.ui.point_lbl.set_label("");
                        self.ui.avg_lbl.set_label("");
                        self.ui.foot_status.set_text("Unavailable");
                        self.ui.apply_btn.set_sensitive(false);
                        self.ui.revert_btn.set_sensitive(false);
                    }
                }
            }
            _ => {}
        }
    }
}

fn start_profile_fetch(ui: &Rc<UiRefs>, target: Profile) {
    let req_id = ui.state.borrow_mut().begin_fetch(target);
    ui.profile_dd.set_tooltip_text(Some(target.cli_name()));
    ui.canvas.set_enabled(false);
    ui.frame.set_sensitive(true);
    ui.presets_bar.set_sensitive(false);
    ui.point_controls.set_sensitive(false);
    ui.enable_sw.set_sensitive(false);
    for btn in ui.fan_buttons.values() {
        btn.set_sensitive(false);
    }
    ui.auto_cta.set_visible(false);
    ui.temp_spin.set_sensitive(false);
    ui.speed_spin.set_sensitive(false);
    ui.apply_btn.set_sensitive(false);
    ui.revert_btn.set_sensitive(false);
    ui.foot_status.set_text("Loading…");
    set_pill_tone(&ui.mode_pill, "Loading…", "dim");
    ui.ctx.hub.send(GuiCommand::FetchFanCurves {
        profile: target,
        request_id: req_id,
    });
}

fn maybe_follow_profile(ui: &Rc<UiRefs>, prof: Profile) {
    let should_fetch = {
        let mut st = ui.state.borrow_mut();
        st.active_profile = Some(prof);
        if (!st.follow && prof != st.requested_profile) || st.loading || st.any_dirty() {
            return;
        }
        st.follow = true;
        if prof == st.requested_profile && st.displayed_profile == Some(prof) {
            return;
        }
        true
    };
    if should_fetch {
        ui.quiet.set(true);
        if let Some(idx) = PROFILE_ORDER.iter().position(|&x| x == prof) {
            ui.profile_dd.set_selected(idx as u32);
        }
        ui.quiet.set(false);
        if ui.state.borrow().loaded_once {
            start_profile_fetch(ui, prof);
        } else {
            ui.state.borrow_mut().requested_profile = prof;
            ui.profile_dd.set_tooltip_text(Some(prof.cli_name()));
        }
    }
}

fn show_active_fan(ui: &Rc<UiRefs>) {
    let (draft_opt, unit) = {
        let st = ui.state.borrow();
        (st.current_draft().cloned(), st.temp_unit.clone())
    };
    if let Some(d) = draft_opt {
        ui.quiet.set(true);
        ui.enable_sw.set_active(d.draft_enabled);
        ui.canvas.set_temp_unit(&unit);
        ui.canvas.set_saved_points(Some(d.verified_points));
        ui.canvas.set_points(d.draft_points);
        ui.canvas.set_enabled(d.draft_enabled);
        ui.quiet.set(false);
    }
    update_dirty_and_readout(ui);
}

fn update_dirty_and_readout(ui: &Rc<UiRefs>) {
    let (locked, submitting, can_apply, dirty, any_custom, err_opt) = {
        let st = ui.state.borrow();
        let locked = st.is_target_locked();
        let submitting = st.any_submitting_for(st.requested_profile);
        let can_apply = st.can_apply() && !submitting;
        let dirty = !locked && st.has_dirty_for(st.requested_profile);
        let cur = st.current_draft();
        let custom = cur.is_some_and(|d| d.draft_enabled);
        let err = cur.and_then(|d| d.last_error.clone());
        (locked, submitting, can_apply, dirty, custom, err)
    };
    ui.apply_btn.set_sensitive(can_apply);
    ui.revert_btn.set_sensitive(dirty && !submitting);
    ui.auto_cta.set_visible(!locked && !any_custom);
    ui.temp_spin.set_sensitive(!locked && any_custom);
    ui.speed_spin.set_sensitive(!locked && any_custom);
    if locked {
        set_pill_tone(&ui.mode_pill, "Loading…", "dim");
        ui.foot_status.set_text("Loading…");
    } else if submitting {
        set_pill_tone(&ui.mode_pill, "Applying…", "dim");
        ui.foot_status.set_text("Applying…");
    } else if err_opt.is_some() {
        set_pill_tone(&ui.mode_pill, "Apply failed — retry", "err");
        ui.mode_pill.set_tooltip_text(err_opt.as_deref());
        ui.foot_status.set_text("Apply failed — retry");
    } else if dirty {
        set_pill_tone(&ui.mode_pill, "Unsaved changes", "warn");
        ui.mode_pill.set_tooltip_text(None);
        ui.foot_status.set_text("Unsaved changes");
    } else if any_custom {
        set_pill_tone(&ui.mode_pill, "Custom curve active", "ok");
        ui.mode_pill.set_tooltip_text(None);
        ui.foot_status.set_text("Saved");
    } else {
        set_pill_tone(&ui.mode_pill, "Firmware automatic", "dim");
        ui.mode_pill.set_tooltip_text(None);
        ui.foot_status.set_text("Firmware automatic");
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
    if let Some(d) = st.current_draft() {
        let idx = ui.canvas.selected().min(7);
        let (t_lo, t_hi) = d.limits_for(idx);
        let pt = d.draft_points[idx];
        let pct = pwm_to_pct(pt.pwm).round();
        let (warn_opt, avg_pct) = check_curve_safety(&d.draft_points, d.draft_enabled);

        ui.point_lbl
            .set_label(&format!("Point {} of 8 · bounds {t_lo}–{t_hi} °C", idx + 1));
        ui.avg_lbl.set_label(&format!("Average duty: {avg_pct}%"));

        ui.quiet.set(true);
        ui.temp_spin.set_range(t_lo as f64, t_hi as f64);
        ui.temp_spin.set_value(pt.temp as f64);
        ui.speed_spin.set_value(pct);
        ui.quiet.set(false);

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
        ui.point_lbl.set_label("");
        ui.avg_lbl.set_label("");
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
        let txt = if short.contains("CPU") {
            match cpu_t {
                Some(t) => format!(
                    "{short} now {} · {}",
                    fmt_temp(Some(t), temp_unit),
                    fmt_rpm(Some(rpm))
                ),
                None => format!("{short} now {}", fmt_rpm(Some(rpm))),
            }
        } else if short.contains("GPU") {
            match gpu_t {
                Some(t) => format!(
                    "{short} now {} · {}",
                    fmt_temp(Some(t), temp_unit),
                    fmt_rpm(Some(rpm))
                ),
                None if rpm == 0 => format!("{short} now sleeping"),
                None => format!("{short} now {} · sleeping", fmt_rpm(Some(rpm))),
            }
        } else {
            format!("{short} now {}", fmt_rpm(Some(rpm)))
        };
        if lbl.text() != txt {
            lbl.set_text(&txt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FansEditorState;
    use crate::viewmodels::FanPreset;
    use asusius_core::models::{FanCurve, Profile};

    fn sample_curves() -> Vec<FanCurve> {
        vec![
            FanCurve {
                fan: "cpu".into(),
                points: FanPreset::Balanced.points().to_vec(),
                enabled: false,
            },
            FanCurve {
                fan: "gpu".into(),
                points: FanPreset::Balanced.points().to_vec(),
                enabled: false,
            },
        ]
    }

    #[test]
    fn c1_drafts_are_keyed_by_profile_and_delayed_replies_never_cross_apply() {
        let mut st = FansEditorState::new(Profile::Quiet);
        let req1 = st.begin_fetch(Profile::Quiet);
        let curves = sample_curves();
        assert!(st.on_curves_loaded(Profile::Quiet, req1, Ok(&curves)));
        assert!(!st.is_target_locked());

        // Edit Quiet CPU curve
        assert!(st.load_preset(FanPreset::Turbo).is_some());
        assert!(st.has_dirty_for(Profile::Quiet));
        assert!(st.can_apply());

        // Rapidly switch Balanced (req2) -> Performance (req3)
        let req2 = st.begin_fetch(Profile::Balanced);
        assert!(st.is_target_locked());
        assert!(!st.can_apply());

        let req3 = st.begin_fetch(Profile::Performance);
        assert!(st.is_target_locked());
        assert!(!st.can_apply());

        // Delayed Balanced reply must be ignored and keep editor locked
        assert!(!st.on_curves_loaded(Profile::Balanced, req2, Ok(&curves)));
        assert!(st.is_target_locked());
        assert!(!st.can_apply());
        assert!(st.dirty_curves_for_apply().is_empty());

        // Performance reply unlocks Performance cleanly with zero dirty curves
        assert!(st.on_curves_loaded(Profile::Performance, req3, Ok(&curves)));
        assert!(!st.is_target_locked());
        assert!(!st.can_apply());
        assert!(st.dirty_curves_for_apply().is_empty());

        // Returning to Quiet preserves the kept draft for Quiet
        let req4 = st.begin_fetch(Profile::Quiet);
        assert!(st.on_curves_loaded(Profile::Quiet, req4, Ok(&curves)));
        assert!(st.has_dirty_for(Profile::Quiet));
        assert!(st.can_apply());
        let to_apply = st.dirty_curves_for_apply();
        assert_eq!(to_apply.len(), 1);
        assert_eq!(to_apply[0].fan, "cpu");
    }

    #[test]
    fn c2_partial_fan_failure_keeps_failed_fan_dirty_and_edit_during_flight_survives() {
        let mut st = FansEditorState::new(Profile::Balanced);
        let req = st.begin_fetch(Profile::Balanced);
        let curves = sample_curves();
        assert!(st.on_curves_loaded(Profile::Balanced, req, Ok(&curves)));

        // Edit both CPU and GPU
        assert!(st.load_preset(FanPreset::Cool).is_some());
        st.fan = "GPU".into();
        assert!(st.load_preset(FanPreset::Turbo).is_some());
        let submissions = st.begin_submit_dirty();
        assert_eq!(submissions.len(), 2);

        let (cpu_rev, cpu_curve) = submissions
            .iter()
            .find(|(k, _, _)| k == "CPU")
            .map(|(_, r, c)| (*r, c.clone()))
            .unwrap();
        let (gpu_rev, gpu_curve) = submissions
            .iter()
            .find(|(k, _, _)| k == "GPU")
            .map(|(_, r, c)| (*r, c.clone()))
            .unwrap();

        // CPU write + readback succeeds, GPU fails.
        assert_eq!(
            st.on_fan_curve_applied(Profile::Balanced, "CPU", cpu_rev, Ok(&cpu_curve)),
            Some(true)
        );
        assert_eq!(
            st.on_fan_curve_applied(
                Profile::Balanced,
                "GPU",
                gpu_rev,
                Err("asusd GPU write failed")
            ),
            Some(false)
        );

        assert!(!st.draft_for(Profile::Balanced, "CPU").unwrap().is_dirty());
        let gpu_draft = st.draft_for(Profile::Balanced, "GPU").unwrap();
        assert!(gpu_draft.is_dirty());
        assert_eq!(
            gpu_draft.last_error.as_deref(),
            Some("asusd GPU write failed")
        );
        let retry = st.dirty_curves_for_apply();
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].fan, "gpu");

        // Edit GPU again while a retry is in flight -> rev1 Ok preserves newer rev2 draft!
        let retry_sub = st.begin_submit_dirty();
        assert_eq!(retry_sub.len(), 1);
        let rev_in_flight = retry_sub[0].1;

        assert!(st.load_preset(FanPreset::Silent).is_some());
        assert_eq!(
            st.on_fan_curve_applied(Profile::Balanced, "GPU", rev_in_flight, Ok(&gpu_curve)),
            Some(false)
        );
        let gpu_after = st.draft_for(Profile::Balanced, "GPU").unwrap();
        assert!(gpu_after.is_dirty());
        assert_eq!(gpu_after.verified_points, gpu_curve.points.as_slice());
        assert_eq!(gpu_after.draft_points, FanPreset::Silent.points());
    }
}
