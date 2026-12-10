// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Display control page: built-in/primary resolution & linked refresh-rate bar
//! with Undo toast action, canonical `panel_overdrive` switch, and VRR guidance.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_sys::display::{DisplayState, MonitorInfo};
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{action_button, esc, info_row, prefs_scroll_page, PageContext};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;

fn pick_primary_monitor(state: &DisplayState) -> Option<&MonitorInfo> {
    state
        .monitors
        .iter()
        .find(|m| m.is_builtin)
        .or_else(|| state.monitors.iter().find(|m| m.is_primary))
        .or_else(|| state.monitors.first())
}

struct PendingRateUndo {
    connector: String,
    prev_hz: f64,
    new_label: String,
}

struct UiRefs {
    ctx: PageContext,
    panel_grp: adw::PreferencesGroup,
    res_val: gtk4::Label,
    rate_row: adw::PreferencesRow,
    rate_body: gtk4::Box,
    rate_box: gtk4::Box,
    overdrive_row: adw::SwitchRow,
    msg_row: adw::ActionRow,
    vrr_row: adw::ActionRow,

    last_state: RefCell<Option<DisplayState>>,
    quiet: Cell<bool>,
    last_od: Cell<Option<bool>>,
    od_write_pending: Cell<Option<bool>>,
    pending_rate_undo: RefCell<Option<PendingRateUndo>>,
}

pub struct DisplayPage {
    root: adw::PreferencesPage,
    ui: Rc<UiRefs>,
}

impl DisplayPage {
    pub fn new(ctx: PageContext) -> Self {
        let panel_grp = adw::PreferencesGroup::new();
        panel_grp.set_title("Built-in display");
        let ref_btn = action_button("Refresh", "flat", Some("view-refresh-symbolic"));
        let hub_r = Rc::clone(&ctx.hub);
        ref_btn.connect_clicked(move |_| {
            hub_r.send(GuiCommand::FetchDisplayState);
            hub_r.send(GuiCommand::FetchPanelOverdrive);
        });
        panel_grp.set_header_suffix(Some(&ref_btn));

        let res_row = adw::ActionRow::new();
        res_row.set_title(&esc("Resolution"));
        let res_val = gtk4::Label::new(Some("–"));
        res_val.add_css_class("numeric");
        res_val.add_css_class("dim-label");
        res_val.set_xalign(1.0);
        res_val.set_valign(gtk4::Align::Center);
        res_row.add_suffix(&res_val);

        let rate_row = adw::PreferencesRow::new();
        rate_row.set_title("Refresh rate");
        rate_row.set_activatable(false);

        let rate_body = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        rate_body.set_margin_start(12);
        rate_body.set_margin_end(12);
        rate_body.set_margin_top(10);
        rate_body.set_margin_bottom(10);

        let rate_text = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        rate_text.set_hexpand(true);
        rate_text.set_valign(gtk4::Align::Center);
        let rt_title = gtk4::Label::new(Some("Refresh rate"));
        rt_title.add_css_class("title");
        rt_title.set_xalign(0.0);
        rt_title.set_wrap(true);
        rt_title.set_wrap_mode(pango::WrapMode::WordChar);
        let rt_sub = gtk4::Label::new(Some("Higher is smoother, lower saves battery"));
        rt_sub.add_css_class("subtitle");
        rt_sub.add_css_class("caption");
        rt_sub.set_xalign(0.0);
        rt_sub.set_wrap(true);
        rt_sub.set_wrap_mode(pango::WrapMode::WordChar);
        rate_text.append(&rt_title);
        rate_text.append(&rt_sub);

        let rate_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        rate_box.set_valign(gtk4::Align::Center);
        rate_box.add_css_class("linked");
        rate_body.append(&rate_text);
        rate_body.append(&rate_box);
        rate_row.set_child(Some(&rate_body));

        let overdrive_row = adw::SwitchRow::new();
        overdrive_row.set_title(&esc("Panel overdrive"));
        overdrive_row.set_subtitle(&esc("Faster pixel response, less motion blur"));

        let msg_row = info_row(
            "Display settings unavailable",
            "",
            "dialog-warning-symbolic",
        );
        msg_row.set_visible(false);

        panel_grp.add(&res_row);
        panel_grp.add(&rate_row);
        panel_grp.add(&overdrive_row);
        panel_grp.add(&msg_row);

        let vrr_grp = adw::PreferencesGroup::new();
        vrr_grp.set_title("Variable refresh rate");
        let vrr_row = info_row(
            "Enable in desktop settings",
            "On GNOME 46+ enable the “variable-refresh-rate” Mutter feature and choose it in Settings › Displays; on KDE Plasma, Sway, or Hyprland turn on Adaptive Sync in your compositor settings.",
            "preferences-desktop-display-symbolic",
        );
        vrr_grp.add(&vrr_row);

        let root = prefs_scroll_page(&[&panel_grp, &vrr_grp]);

        let ui = Rc::new(UiRefs {
            ctx,
            panel_grp,
            res_val,
            rate_row,
            rate_body,
            rate_box,
            overdrive_row: overdrive_row.clone(),
            msg_row,
            vrr_row,
            last_state: RefCell::new(None),
            quiet: Cell::new(false),
            last_od: Cell::new(None),
            od_write_pending: Cell::new(None),
            pending_rate_undo: RefCell::new(None),
        });

        let ui_od = Rc::downgrade(&ui);
        overdrive_row.connect_active_notify(move |s| {
            let Some(u) = ui_od.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let target = s.is_active();
            let prev = u.last_od.get().unwrap_or(!target);
            u.od_write_pending.set(Some(prev));
            u.ctx.hub.send(GuiCommand::SetPanelOverdrive(target));
        });

        Self { root, ui }
    }
}

fn clear_rate_box(rate_box: &gtk4::Box) {
    while let Some(child) = rate_box.first_child() {
        rate_box.remove(&child);
    }
}

fn apply_display_state(ui: &Rc<UiRefs>, state: &DisplayState) {
    ui.msg_row.set_visible(false);
    ui.msg_row.set_tooltip_text(None);
    *ui.last_state.borrow_mut() = Some(state.clone());

    clear_rate_box(&ui.rate_box);

    let Some(mon) = pick_primary_monitor(state) else {
        ui.rate_row.set_sensitive(false);
        ui.res_val.set_text("–");
        return;
    };
    let Some(cur) = mon.current_mode() else {
        ui.rate_row.set_sensitive(false);
        ui.res_val.set_text("–");
        return;
    };

    ui.panel_grp.set_title(&esc(if mon.is_builtin {
        "Built-in display"
    } else if mon.display_name.is_empty() {
        &mon.connector
    } else {
        &mon.display_name
    }));
    ui.res_val
        .set_text(&format!("{} × {}", cur.width, cur.height));

    let opts = mon.refresh_options();
    ui.quiet.set(true);
    let mut first: Option<gtk4::ToggleButton> = None;
    for mode in opts {
        let lbl = mode.label();
        let b = gtk4::ToggleButton::with_label(&lbl);
        b.add_css_class("numeric");
        if let Some(ref g) = first {
            b.set_group(Some(g));
        } else {
            first = Some(b.clone());
        }
        b.set_active(mode.is_current);

        let ui_p = Rc::downgrade(ui);
        let conn = mon.connector.clone();
        let target_hz = mode.refresh_hz;
        let prev_hz = cur.refresh_hz;
        let new_lbl = lbl;
        b.connect_toggled(move |btn| {
            let Some(u) = ui_p.upgrade() else { return };
            if u.quiet.get() || !btn.is_active() {
                return;
            }
            let Some(st) = u.last_state.borrow().clone() else {
                return;
            };
            *u.pending_rate_undo.borrow_mut() = Some(PendingRateUndo {
                connector: conn.clone(),
                prev_hz,
                new_label: new_lbl.clone(),
            });
            u.ctx.hub.send(GuiCommand::ApplyDisplayRefresh {
                state: st,
                connector: conn.clone(),
                hz: target_hz,
            });
        });
        ui.rate_box.append(&b);
    }
    ui.quiet.set(false);
    ui.rate_row.set_sensitive(true);

    ui.vrr_row.set_title(&esc(if mon.vrr_supported {
        "Supported by this panel"
    } else {
        "Enable in desktop settings"
    }));
}

impl PageWidget for DisplayPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ui.ctx.hub.send(GuiCommand::FetchDisplayState);
        self.ui.ctx.hub.send(GuiCommand::FetchPanelOverdrive);
    }

    fn on_refresh(&mut self) {
        self.on_shown();
    }

    fn on_breakpoint(&mut self, level: u8) {
        let stacked = level >= 2;
        self.ui.rate_body.set_orientation(if stacked {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.ui.rate_box.set_halign(if stacked {
            gtk4::Align::Start
        } else {
            gtk4::Align::End
        });
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::DisplayStateLoaded(res) => match res {
                Ok(state) => {
                    apply_display_state(&self.ui, state);
                    if let Some(undo) = self.ui.pending_rate_undo.borrow_mut().take() {
                        let st_undo = state.clone();
                        let conn_undo = undo.connector;
                        let prev_hz = undo.prev_hz;
                        let hub_w = Rc::downgrade(&self.ui.ctx.hub);
                        (self.ui.ctx.toast_action)(
                            &format!("Refresh rate set to {}", undo.new_label),
                            "Undo",
                            Box::new(move || {
                                if let Some(hub) = hub_w.upgrade() {
                                    hub.send(GuiCommand::ApplyDisplayRefresh {
                                        state: st_undo.clone(),
                                        connector: conn_undo.clone(),
                                        hz: prev_hz,
                                    });
                                }
                            }),
                        );
                    }
                }
                Err(e) => {
                    *self.ui.pending_rate_undo.borrow_mut() = None;
                    self.ui.rate_row.set_sensitive(false);
                    self.ui.res_val.set_text("–");
                    self.ui.msg_row.set_subtitle(&esc(
                        "The desktop's display service did not report the screen's current mode (available under GNOME/Mutter; use your compositor's display settings elsewhere). Press Ctrl+R to try again.",
                    ));
                    self.ui.msg_row.set_tooltip_text(Some(e));
                    self.ui.msg_row.set_visible(true);
                }
            },
            GuiEvent::PanelOverdriveLoaded(res) => {
                let prev_write = self.ui.od_write_pending.take();
                self.ui.quiet.set(true);
                match res {
                    Ok(on) => {
                        self.ui.last_od.set(Some(*on));
                        self.ui.overdrive_row.set_sensitive(true);
                        self.ui
                            .overdrive_row
                            .set_subtitle(&esc("Faster pixel response, less motion blur"));
                        self.ui.overdrive_row.set_tooltip_text(None);
                        self.ui.overdrive_row.set_active(*on);
                    }
                    Err(e) => {
                        if let Some(prev) = prev_write {
                            self.ui.overdrive_row.set_active(prev);
                            self.ui.overdrive_row.set_sensitive(true);
                        } else {
                            self.ui.last_od.set(None);
                            self.ui.overdrive_row.set_active(false);
                            self.ui.overdrive_row.set_sensitive(false);
                            let sub = format!(
                                "Panel overdrive is not available on this laptop (firmware settings could not be read: {e})"
                            );
                            self.ui.overdrive_row.set_subtitle(&esc(&sub));
                            self.ui.overdrive_row.set_tooltip_text(Some(e));
                        }
                    }
                }
                self.ui.quiet.set(false);
            }
            GuiEvent::ActionErr(_) if self.ui.pending_rate_undo.borrow_mut().take().is_some() => {
                self.ui.ctx.hub.send(GuiCommand::FetchDisplayState);
            }
            _ => {}
        }
    }
}
