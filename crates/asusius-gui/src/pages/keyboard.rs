// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Keyboard Lighting control page: Backlight brightness, Hardware Aura, and 10 Software Effects.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_core::config::AppConfig;
use asusius_core::models::{aura_direction_from_name, aura_speed_from_name, KbdEffect};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    action_button, pill_label, prefs_scroll_page, rgb_from_rgba, rgba_from_rgb, set_pill_tone,
    PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::{format_hex_rgb, parse_hex_color_rgb, SOFTWARE_EFFECTS};
use crate::widgets::{ColorSwatch, KeyboardPreview};

const HW_MODES: [(u32, &str); 5] = [
    (0, "Static"),
    (1, "Breathe"),
    (2, "Strobe / Cycle"),
    (3, "Rainbow"),
    (10, "Pulse"),
];

const QUICK_PALETTES: [(&str, [u8; 3]); 5] = [
    ("Bordeaux", [0x9e, 0x2a, 0x47]),
    ("Merlot Gold", [0xd1, 0xb8, 0x8f]),
    ("Arctic White", [0xff, 0xff, 0xff]),
    ("Sage Mint", [0x7f, 0xae, 0x9f]),
    ("Amber Warm", [0xe6, 0x8a, 0x2e]),
];

pub struct KeyboardPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    preview: KeyboardPreview,
    swatch: ColorSwatch,
    bri_btns: Vec<gtk4::ToggleButton>,
    quiet_bri: Rc<Cell<bool>>,
    mode_dd: adw::ComboRow,
    c1_btn: gtk4::ColorDialogButton,
    c2_btn: gtk4::ColorDialogButton,
    speed_dd: adw::ComboRow,
    dir_dd: adw::ComboRow,
    soft_pick: adw::ComboRow,
    soft_c1: gtk4::ColorDialogButton,
    soft_c2: gtk4::ColorDialogButton,
    soft_fps: adw::SpinRow,
    soft_notif: adw::SwitchRow,
    daemon_pill: gtk4::Label,
    cur_cfg: Rc<RefCell<AppConfig>>,
    cur_rgb: Rc<RefCell<[u8; 3]>>,
    cur_bri: Rc<Cell<u32>>,
    anim_timer: Rc<RefCell<Option<glib::SourceId>>>,
    anim_phase: Rc<Cell<f64>>,
    visible_flag: Rc<Cell<bool>>,
}

impl KeyboardPage {
    pub fn new(ctx: PageContext) -> Self {
        let cur_cfg = Rc::new(RefCell::new(AppConfig::default()));
        let cur_rgb = Rc::new(RefCell::new([0x9e, 0x2a, 0x47]));
        let cur_bri = Rc::new(Cell::new(3));
        let quiet_bri = Rc::new(Cell::new(false));
        let anim_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let anim_phase = Rc::new(Cell::new(0.0));
        let visible_flag = Rc::new(Cell::new(false));

        // 1. Live Preview Header
        let g_prev = adw::PreferencesGroup::new();
        g_prev.set_title("Keyboard Preview");
        let preview = KeyboardPreview::new(460, 120);
        preview.set_rgb([0x9e, 0x2a, 0x47], 3);
        g_prev.add(preview.widget());

        // 2. Backlight Brightness
        let g_bri = adw::PreferencesGroup::new();
        g_bri.set_title("Backlight");
        let bri_row = adw::ActionRow::new();
        bri_row.set_title("Brightness Level");
        let bri_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        bri_box.add_css_class("linked");
        let mut bri_btns = Vec::new();
        let mut first_b: Option<gtk4::ToggleButton> = None;
        for (lvl, label_txt) in [(0u32, "Off"), (1, "Low"), (2, "Med"), (3, "High")] {
            let b = gtk4::ToggleButton::with_label(label_txt);
            if lvl == 3 {
                b.set_active(true);
            }
            if let Some(ref g) = first_b {
                b.set_group(Some(g));
            } else {
                first_b = Some(b.clone());
            }
            let hub_b = Rc::clone(&ctx.hub);
            let qb = Rc::clone(&quiet_bri);
            let cb = Rc::clone(&cur_bri);
            let cr = Rc::clone(&cur_rgb);
            let pv = preview.clone();
            b.connect_toggled(move |btn| {
                if btn.is_active() && !qb.get() {
                    cb.set(lvl);
                    pv.set_rgb(*cr.borrow(), lvl);
                    hub_b.send(GuiCommand::SetKbdBrightness(lvl));
                }
            });
            bri_box.append(&b);
            bri_btns.push(b);
        }
        bri_row.add_suffix(&bri_box);
        g_bri.add(&bri_row);

        // 3. Hardware Aura Effect
        let g_hw = adw::PreferencesGroup::new();
        g_hw.set_title("Hardware Aura Effect");
        g_hw.set_description(Some(
            "Runs natively on the keyboard controller with zero CPU cost.",
        ));
        let hw_apply = action_button("Apply", "suggested-action", None);
        hw_apply.set_tooltip_text(Some("Apply Hardware Effect"));
        g_hw.set_header_suffix(Some(&hw_apply));

        let mode_titles: Vec<&str> = HW_MODES.iter().map(|(_, t)| *t).collect();
        let mode_dd = adw::ComboRow::new();
        mode_dd.set_title("Aura Mode");
        mode_dd.set_model(Some(&gtk4::StringList::new(&mode_titles)));
        let swatch = ColorSwatch::new([0x9e, 0x2a, 0x47], 28);
        mode_dd.add_suffix(swatch.widget());
        g_hw.add(&mode_dd);

        let c1_dlg = gtk4::ColorDialog::new();
        c1_dlg.set_with_alpha(false);
        let c1_btn = gtk4::ColorDialogButton::new(Some(c1_dlg));
        c1_btn.set_rgba(&rgba_from_rgb([0x9e, 0x2a, 0x47]));
        c1_btn.set_valign(gtk4::Align::Center);
        let c1_row = adw::ActionRow::new();
        c1_row.set_title("Primary Colour");
        c1_row.add_suffix(&c1_btn);
        g_hw.add(&c1_row);

        let c2_dlg = gtk4::ColorDialog::new();
        c2_dlg.set_with_alpha(false);
        let c2_btn = gtk4::ColorDialogButton::new(Some(c2_dlg));
        c2_btn.set_rgba(&rgba_from_rgb([0xd1, 0xb8, 0x8f]));
        c2_btn.set_valign(gtk4::Align::Center);
        let c2_row = adw::ActionRow::new();
        c2_row.set_title("Secondary Colour");
        c2_row.add_suffix(&c2_btn);
        g_hw.add(&c2_row);

        let pal_row = adw::ActionRow::new();
        pal_row.set_title("Quick Swatches");
        g_hw.add(&pal_row);

        let pal_flow = gtk4::FlowBox::new();
        pal_flow.set_selection_mode(gtk4::SelectionMode::None);
        pal_flow.set_min_children_per_line(1);
        pal_flow.set_max_children_per_line(5);
        pal_flow.set_column_spacing(6);
        pal_flow.set_row_spacing(6);
        pal_flow.set_margin_top(6);
        pal_flow.set_margin_bottom(6);
        for (name, rgb) in QUICK_PALETTES {
            let pb = action_button(name, "", None);
            let sw = swatch.clone();
            let pv = preview.clone();
            let cr = Rc::clone(&cur_rgb);
            let cb = Rc::clone(&cur_bri);
            pb.connect_clicked(glib::clone!(
                #[weak]
                c1_btn,
                move |_| {
                    c1_btn.set_rgba(&rgba_from_rgb(rgb));
                    sw.set_rgb(rgb);
                    *cr.borrow_mut() = rgb;
                    pv.set_rgb(rgb, cb.get());
                }
            ));
            pal_flow.insert(&pb, -1);
        }
        g_hw.add(&pal_flow);

        let speed_dd = adw::ComboRow::new();
        speed_dd.set_title("Speed");
        speed_dd.set_model(Some(&gtk4::StringList::new(&["Low", "Medium", "High"])));
        speed_dd.set_selected(1);
        g_hw.add(&speed_dd);

        let dir_dd = adw::ComboRow::new();
        dir_dd.set_title("Direction");
        dir_dd.set_model(Some(&gtk4::StringList::new(&[
            "Right", "Left", "Up", "Down",
        ])));
        g_hw.add(&dir_dd);

        let hub_hw = Rc::clone(&ctx.hub);
        hw_apply.connect_clicked(glib::clone!(
            #[weak]
            c1_btn,
            #[weak]
            c2_btn,
            #[weak]
            mode_dd,
            #[weak]
            speed_dd,
            #[weak]
            dir_dd,
            move |_| {
                let mode = HW_MODES
                    .get(mode_dd.selected() as usize)
                    .map(|(id, _)| *id)
                    .unwrap_or(0);
                let c1 = rgb_from_rgba(&c1_btn.rgba());
                let c2 = rgb_from_rgba(&c2_btn.rgba());
                let sp_name = match speed_dd.selected() {
                    0 => "low",
                    2 => "high",
                    _ => "med",
                };
                let dir_name = match dir_dd.selected() {
                    1 => "left",
                    2 => "up",
                    3 => "down",
                    _ => "right",
                };
                hub_hw.send(GuiCommand::SetKbdEffect(KbdEffect {
                    mode,
                    zone: 0,
                    colour1: c1,
                    colour2: c2,
                    speed: aura_speed_from_name(sp_name),
                    direction: aura_direction_from_name(dir_name),
                }));
            }
        ));

        // 4. Software Effects (asusiusd)
        let g_soft = adw::PreferencesGroup::new();
        g_soft.set_title("Software Effects (asusiusd)");
        g_soft.set_description(Some(
            "Daemon-driven reactive, audio, ambient, and gradient RGB effects.",
        ));
        let daemon_pill = pill_label("Daemon status", "dim");
        let soft_apply = action_button("Apply", "suggested-action", None);
        soft_apply.set_tooltip_text(Some("Save & Apply Effect"));
        g_soft.set_header_suffix(Some(&soft_apply));

        let engine_row = adw::ActionRow::new();
        engine_row.set_title("Daemon Effect Engine");
        engine_row.add_suffix(&daemon_pill);
        g_soft.add(&engine_row);

        let mut soft_titles = vec!["Off (use hardware effect)"];
        for fx in SOFTWARE_EFFECTS {
            soft_titles.push(fx.title);
        }
        let soft_pick = adw::ComboRow::new();
        soft_pick.set_title("Software Effect");
        soft_pick.set_model(Some(&gtk4::StringList::new(&soft_titles)));
        g_soft.add(&soft_pick);

        let sc1_dlg = gtk4::ColorDialog::new();
        sc1_dlg.set_with_alpha(false);
        let soft_c1 = gtk4::ColorDialogButton::new(Some(sc1_dlg));
        soft_c1.set_rgba(&rgba_from_rgb([0x9e, 0x2a, 0x47]));
        soft_c1.set_valign(gtk4::Align::Center);
        let sc1_row = adw::ActionRow::new();
        sc1_row.set_title("Effect Colour 1");
        sc1_row.add_suffix(&soft_c1);
        g_soft.add(&sc1_row);

        let sc2_dlg = gtk4::ColorDialog::new();
        sc2_dlg.set_with_alpha(false);
        let soft_c2 = gtk4::ColorDialogButton::new(Some(sc2_dlg));
        soft_c2.set_rgba(&rgba_from_rgb([0xd1, 0xb8, 0x8f]));
        soft_c2.set_valign(gtk4::Align::Center);
        let sc2_row = adw::ActionRow::new();
        sc2_row.set_title("Effect Colour 2");
        sc2_row.add_suffix(&soft_c2);
        g_soft.add(&sc2_row);

        let soft_fps = adw::SpinRow::with_range(5.0, 60.0, 5.0);
        soft_fps.set_title("Target FPS");
        soft_fps.set_value(30.0);
        g_soft.add(&soft_fps);

        let soft_notif = adw::SwitchRow::new();
        soft_notif.set_title("Flash on Desktop Notifications");
        g_soft.add(&soft_notif);

        let cfg_rc = Rc::clone(&cur_cfg);
        let hub_sa = Rc::clone(&ctx.hub);
        soft_apply.connect_clicked(glib::clone!(
            #[weak]
            soft_pick,
            #[weak]
            soft_c1,
            #[weak]
            soft_c2,
            #[weak]
            soft_fps,
            #[weak]
            soft_notif,
            move |_| {
                let mut cfg = cfg_rc.borrow().clone();
                let sel = soft_pick.selected() as usize;
                let active_id = if sel == 0 {
                    None
                } else {
                    SOFTWARE_EFFECTS.get(sel - 1).map(|fx| fx.id.to_string())
                };
                let h1 = format_hex_rgb(rgb_from_rgba(&soft_c1.rgba()));
                let h2 = format_hex_rgb(rgb_from_rgba(&soft_c2.rgba()));
                cfg.effects.active = active_id.clone();
                cfg.effects.fps = soft_fps.value().round().clamp(5.0, 60.0) as u32;
                cfg.effects.notifications.enabled = soft_notif.is_active();
                if let Some(ref fx_id) = active_id {
                    cfg.effects.params.insert(
                        fx_id.clone(),
                        serde_json::json!({
                            "colour": h1,
                            "colour1": h1,
                            "colour2": h2,
                        }),
                    );
                }
                *cfg_rc.borrow_mut() = cfg.clone();
                hub_sa.send(GuiCommand::SaveAppConfig {
                    config: cfg,
                    reload_daemon: true,
                });
            }
        ));

        Self {
            root: prefs_scroll_page(&[&g_prev, &g_bri, &g_hw, &g_soft]),
            ctx,
            preview,
            swatch,
            bri_btns,
            quiet_bri,
            mode_dd,
            c1_btn,
            c2_btn,
            speed_dd,
            dir_dd,
            soft_pick,
            soft_c1,
            soft_c2,
            soft_fps,
            soft_notif,
            daemon_pill,
            cur_cfg,
            cur_rgb,
            cur_bri,
            anim_timer,
            anim_phase,
            visible_flag,
        }
    }

    fn stop_anim(&self) {
        if let Some(id) = self.anim_timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn start_anim(&self) {
        self.stop_anim();
        if !self.visible_flag.get() {
            return;
        }
        let pv = self.preview.clone();
        let sw = self.swatch.clone();
        let ph = Rc::clone(&self.anim_phase);
        let cr = Rc::clone(&self.cur_rgb);
        let cb = Rc::clone(&self.cur_bri);
        let sp = self.soft_pick.clone();
        let c1 = self.soft_c1.clone();
        let c2 = self.soft_c2.clone();
        let id = glib::timeout_add_local(
            std::time::Duration::from_millis(80),
            glib::clone!(
                #[weak]
                sp,
                #[weak]
                c1,
                #[weak]
                c2,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    let sel = sp.selected();
                    if sel == 0 {
                        let rgb = *cr.borrow();
                        pv.set_rgb(rgb, cb.get());
                        sw.set_rgb(rgb);
                        return glib::ControlFlow::Continue;
                    }
                    let next = (ph.get() + 0.08) % std::f64::consts::TAU;
                    ph.set(next);
                    let t = (next.sin() + 1.0) * 0.5;
                    let a = rgb_from_rgba(&c1.rgba());
                    let b = rgb_from_rgba(&c2.rgba());
                    let mix = [
                        ((f64::from(a[0]) * (1.0 - t) + f64::from(b[0]) * t).round()) as u8,
                        ((f64::from(a[1]) * (1.0 - t) + f64::from(b[1]) * t).round()) as u8,
                        ((f64::from(a[2]) * (1.0 - t) + f64::from(b[2]) * t).round()) as u8,
                    ];
                    pv.set_rgb(mix, cb.get());
                    sw.set_rgb(mix);
                    glib::ControlFlow::Continue
                }
            ),
        );
        *self.anim_timer.borrow_mut() = Some(id);
    }
}

impl Drop for KeyboardPage {
    fn drop(&mut self) {
        self.stop_anim();
    }
}

impl PageWidget for KeyboardPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.visible_flag.set(true);
        self.ctx.hub.send(GuiCommand::FetchKbdState);
        self.start_anim();
    }

    fn on_hidden(&mut self) {
        self.visible_flag.set(false);
        self.stop_anim();
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        if let Some(ref fx) = status.effects.effect {
            set_pill_tone(&self.daemon_pill, &format!("Live: {fx}"), "ok");
        } else if status.running {
            set_pill_tone(&self.daemon_pill, "Hardware mode", "dim");
        } else {
            set_pill_tone(&self.daemon_pill, "Daemon offline", "warn");
        }
        if let Some(ref hex) = status.effects.rgb {
            if let Some(rgb) = parse_hex_color_rgb(hex) {
                *self.cur_rgb.borrow_mut() = rgb;
                self.preview.set_rgb(rgb, self.cur_bri.get());
            }
        }
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::KbdStateLoaded {
            brightness,
            rgb,
            config,
        } = ev
        {
            self.quiet_bri.set(true);
            let lvl = brightness.0.min(3);
            self.cur_bri.set(lvl);
            if let Some(btn) = self.bri_btns.get(lvl as usize) {
                btn.set_active(true);
            }
            self.quiet_bri.set(false);

            if let Some(st) = rgb {
                self.c1_btn.set_rgba(&rgba_from_rgb(st.mode_data.colour1));
                self.c2_btn.set_rgba(&rgba_from_rgb(st.mode_data.colour2));
                *self.cur_rgb.borrow_mut() = st.mode_data.colour1;
                self.preview.set_rgb(st.mode_data.colour1, lvl);
                self.swatch.set_rgb(st.mode_data.colour1);
                if let Some(pos) = HW_MODES.iter().position(|(id, _)| *id == st.mode) {
                    self.mode_dd.set_selected(pos as u32);
                }
                self.speed_dd.set_selected(st.mode_data.speed.min(2));
                self.dir_dd.set_selected(st.mode_data.direction.min(3));
            }

            *self.cur_cfg.borrow_mut() = (**config).clone();
            let soft_idx = config
                .effects
                .active
                .as_deref()
                .and_then(|id| SOFTWARE_EFFECTS.iter().position(|fx| fx.id == id))
                .map(|i| i + 1)
                .unwrap_or(0);
            self.soft_pick.set_selected(soft_idx as u32);
            self.soft_fps.set_value(f64::from(config.effects.fps));
            self.soft_notif
                .set_active(config.effects.notifications.enabled);
        }
    }
}
