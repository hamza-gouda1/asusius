// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Fan Curves control page: profile/fan selector, presets, interactive 8-point canvas, Apply & Reset.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_core::models::{FanCurve, Profile};
use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{action_button, esc, prefs_scroll_page, PageContext};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::FanPreset;
use crate::widgets::FanCurveCanvas;

pub struct FansPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    profile: Rc<Cell<Profile>>,
    fan_name: Rc<RefCell<String>>,
    curves: Rc<RefCell<Vec<FanCurve>>>,
    enabled_sw: adw::SwitchRow,
    canvas: FanCurveCanvas,
    err_row: adw::ActionRow,
    fan_dd: gtk4::DropDown,
}

impl FansPage {
    pub fn new(ctx: PageContext) -> Self {
        let profile = Rc::new(Cell::new(Profile::Balanced));
        let fan_name = Rc::new(RefCell::new("cpu".to_string()));
        let curves: Rc<RefCell<Vec<FanCurve>>> = Rc::new(RefCell::new(Vec::new()));

        let g_ctrl = adw::PreferencesGroup::new();
        g_ctrl.set_title("Custom Fan Curves");
        g_ctrl.set_description(Some(
            "Drag any node to tune temp (°C) vs duty PWM (0–255). Strict monotonic invariants enforced.",
        ));

        let reset_btn = action_button("Reset", "", Some("edit-undo-symbolic"));
        let apply_btn = action_button("Apply", "suggested-action", None);
        apply_btn.set_tooltip_text(Some("Apply Curve"));
        let hdr_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        hdr_box.append(&reset_btn);
        hdr_box.append(&apply_btn);
        g_ctrl.set_header_suffix(Some(&hdr_box));

        let prof_names = ["Quiet", "Balanced", "Performance"];
        let prof_dd = gtk4::DropDown::from_strings(&prof_names);
        prof_dd.set_selected(1);
        let prof_row = adw::ActionRow::new();
        prof_row.set_title("Target Profile");
        prof_row.add_suffix(&prof_dd);
        g_ctrl.add(&prof_row);

        let fan_dd = gtk4::DropDown::from_strings(&["cpu", "gpu", "mid"]);
        let fan_row = adw::ActionRow::new();
        fan_row.set_title("Fan Channel");
        fan_row.add_suffix(&fan_dd);
        g_ctrl.add(&fan_row);

        let enabled_sw = adw::SwitchRow::new();
        enabled_sw.set_title("Enable custom curve for this profile");
        g_ctrl.add(&enabled_sw);

        let err_row = adw::ActionRow::new();
        err_row.set_title("Hardware Fan Curves");
        err_row.set_visible(false);
        g_ctrl.add(&err_row);

        let g_canvas = adw::PreferencesGroup::new();
        g_canvas.set_title("Curve Editor");
        let preset_box = gtk4::FlowBox::new();
        preset_box.set_selection_mode(gtk4::SelectionMode::None);
        preset_box.set_min_children_per_line(1);
        preset_box.set_max_children_per_line(4);
        preset_box.set_column_spacing(6);
        preset_box.set_row_spacing(6);
        preset_box.set_margin_bottom(8);
        let canvas = FanCurveCanvas::new(|_| {});
        for preset in FanPreset::ALL {
            let pb = action_button(preset.label(), "", None);
            let cv = canvas.clone();
            pb.connect_clicked(move |_| {
                cv.set_points(preset.points());
            });
            preset_box.insert(&pb, -1);
        }
        g_canvas.add(&preset_box);
        g_canvas.add(canvas.widget());

        let pr_c = Rc::clone(&profile);
        let hub_p = Rc::clone(&ctx.hub);
        prof_dd.connect_selected_notify(move |dd| {
            let p = match dd.selected() {
                0 => Profile::Quiet,
                2 => Profile::Performance,
                _ => Profile::Balanced,
            };
            pr_c.set(p);
            hub_p.send(GuiCommand::FetchFanCurves(p));
        });

        let fn_c = Rc::clone(&fan_name);
        let cv_f = canvas.clone();
        let curves_f = Rc::clone(&curves);
        fan_dd.connect_selected_notify(glib::clone!(
            #[weak]
            enabled_sw,
            move |dd| {
                let sel = match dd.selected() {
                    1 => "gpu",
                    2 => "mid",
                    _ => "cpu",
                };
                *fn_c.borrow_mut() = sel.to_string();
                if let Some(found) = curves_f.borrow().iter().find(|c| c.fan == sel) {
                    enabled_sw.set_active(found.enabled);
                    if found.points.len() == 8 {
                        let mut arr = FanPreset::Balanced.points();
                        arr.copy_from_slice(&found.points[..8]);
                        cv_f.set_points(arr);
                    }
                }
            }
        ));

        let pr_a = Rc::clone(&profile);
        let fn_a = Rc::clone(&fan_name);
        let cv_a = canvas.clone();
        let hub_a = Rc::clone(&ctx.hub);
        apply_btn.connect_clicked(glib::clone!(
            #[weak]
            enabled_sw,
            move |_| {
                let pts = cv_a.points().to_vec();
                hub_a.send(GuiCommand::SetFanCurve {
                    profile: pr_a.get(),
                    curve: FanCurve {
                        fan: fn_a.borrow().clone(),
                        points: pts,
                        enabled: enabled_sw.is_active(),
                    },
                });
            }
        ));

        let pr_r = Rc::clone(&profile);
        let hub_r = Rc::clone(&ctx.hub);
        reset_btn.connect_clicked(move |_| {
            hub_r.send(GuiCommand::ResetFanCurves(pr_r.get()));
        });

        Self {
            root: prefs_scroll_page(&[&g_ctrl, &g_canvas]),
            ctx,
            profile,
            fan_name,
            curves,
            enabled_sw,
            canvas,
            err_row,
            fan_dd,
        }
    }
}

impl PageWidget for FansPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ctx
            .hub
            .send(GuiCommand::FetchFanCurves(self.profile.get()));
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, _temp_unit: &str) {
        let t = if *self.fan_name.borrow() == "gpu" {
            snap.fans.dgpu_temp_c.or(snap.dgpu.temp_c)
        } else {
            snap.fans.cpu_temp_c.or(snap.cpu.temp_c)
        };
        self.canvas.set_live_temp(t);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::FanCurvesLoaded { profile, curves } = ev {
            if *profile != self.profile.get() {
                return;
            }
            match curves {
                Ok(list) => {
                    self.err_row.set_visible(false);
                    *self.curves.borrow_mut() = list.clone();
                    let cur_fan = self.fan_name.borrow().clone();
                    let chosen = list
                        .iter()
                        .find(|c| c.fan == cur_fan)
                        .or_else(|| list.first());
                    if let Some(c) = chosen {
                        self.enabled_sw.set_active(c.enabled);
                        if c.points.len() == 8 {
                            let mut arr = FanPreset::Balanced.points();
                            arr.copy_from_slice(&c.points[..8]);
                            self.canvas.set_points(arr);
                        }
                        if c.fan == "gpu" {
                            self.fan_dd.set_selected(1);
                        } else if c.fan == "mid" {
                            self.fan_dd.set_selected(2);
                        }
                    }
                }
                Err(e) => {
                    self.err_row.set_subtitle(&esc(e));
                    self.err_row.set_visible(true);
                }
            }
        }
    }
}
