// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Display control page: Mutter monitor refresh-rate switcher & panel overdrive.

use std::cell::RefCell;
use std::rc::Rc;

use asusius_sys::display::DisplayState;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    action_button, clear_pref_group_rows, esc, pill_label, prefs_scroll_page, PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;

pub struct DisplayPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    mons_grp: adw::PreferencesGroup,
    mon_rows: Vec<gtk4::Widget>,
    last_state: Rc<RefCell<Option<DisplayState>>>,
}

impl DisplayPage {
    pub fn new(ctx: PageContext) -> Self {
        let mons_grp = adw::PreferencesGroup::new();
        mons_grp.set_title("Connected Monitors (Mutter DisplayConfig)");
        mons_grp.set_description(Some(
            "Adjust panel refresh rates persistently over GNOME Mutter D-Bus.",
        ));
        let ref_btn = action_button("Refresh", "", Some("view-refresh-symbolic"));
        let hub = Rc::clone(&ctx.hub);
        ref_btn.connect_clicked(move |_| hub.send(GuiCommand::FetchDisplayState));
        mons_grp.set_header_suffix(Some(&ref_btn));

        let od_grp = adw::PreferencesGroup::new();
        od_grp.set_title("Panel Features");
        let od_sw = adw::SwitchRow::new();
        od_sw.set_title("Panel Overdrive (panel_od)");
        od_sw.set_subtitle("Reduces LCD pixel response times on supported ASUS panels");
        let hub_od = Rc::clone(&ctx.hub);
        od_sw.connect_active_notify(move |s| {
            hub_od.send(GuiCommand::SetPlatformAttr {
                name: "panel_od".into(),
                value: i64::from(s.is_active()),
            });
        });
        od_grp.add(&od_sw);

        Self {
            root: prefs_scroll_page(&[&mons_grp, &od_grp]),
            ctx,
            mons_grp,
            mon_rows: Vec::new(),
            last_state: Rc::new(RefCell::new(None)),
        }
    }
}

impl PageWidget for DisplayPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ctx.hub.send(GuiCommand::FetchDisplayState);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::DisplayStateLoaded(res) = ev {
            clear_pref_group_rows(&self.mons_grp, &mut self.mon_rows);
            match res {
                Ok(state) => {
                    *self.last_state.borrow_mut() = Some(state.clone());
                    for mon in &state.monitors {
                        let r = adw::ActionRow::new();
                        let kind = if mon.is_builtin {
                            "Built-in"
                        } else {
                            "External"
                        };
                        r.set_title(&esc(&format!(
                            "{} ({} · {kind})",
                            mon.display_name, mon.connector
                        )));
                        let cur_desc = mon
                            .current_mode()
                            .map(|m| {
                                format!(
                                    "{}x{} @ {} · Scale {:.0}%{}",
                                    m.width,
                                    m.height,
                                    m.label(),
                                    mon.scale * 100.0,
                                    if mon.vrr_supported { " · VRR" } else { "" }
                                )
                            })
                            .unwrap_or_else(|| "No active mode".into());
                        r.set_subtitle(&esc(&cur_desc));

                        let opts = mon.refresh_options();
                        let labels: Vec<String> = opts.iter().map(|m| m.label()).collect();
                        let str_refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
                        let dd = gtk4::DropDown::from_strings(&str_refs);
                        if let Some(cur_idx) = opts.iter().position(|m| m.is_current) {
                            dd.set_selected(cur_idx as u32);
                        }
                        dd.set_valign(gtk4::Align::Center);
                        r.add_suffix(&dd);

                        let rates: Vec<f64> = opts.iter().map(|m| m.refresh_hz).collect();
                        let apply_b = action_button("Apply", "suggested-action", None);
                        let st_rc = Rc::clone(&self.last_state);
                        let conn = mon.connector.clone();
                        let hub = Rc::clone(&self.ctx.hub);
                        apply_b.connect_clicked(move |_| {
                            if let Some(ref st) = *st_rc.borrow() {
                                if let Some(&hz) = rates.get(dd.selected() as usize) {
                                    hub.send(GuiCommand::ApplyDisplayRefresh {
                                        state: st.clone(),
                                        connector: conn.clone(),
                                        hz,
                                    });
                                }
                            }
                        });
                        r.add_suffix(&apply_b);
                        let w: gtk4::Widget = r.upcast();
                        self.mons_grp.add(&w);
                        self.mon_rows.push(w);
                    }
                    if state.monitors.is_empty() {
                        let r = adw::ActionRow::new();
                        r.set_title("No displays reported");
                        let w: gtk4::Widget = r.upcast();
                        self.mons_grp.add(&w);
                        self.mon_rows.push(w);
                    }
                }
                Err(e) => {
                    let r = adw::ActionRow::new();
                    r.set_title("Mutter DisplayConfig unavailable");
                    r.set_subtitle(&esc(e));
                    r.add_suffix(&pill_label("Wayland", "dim"));
                    let w: gtk4::Widget = r.upcast();
                    self.mons_grp.add(&w);
                    self.mon_rows.push(w);
                }
            }
        }
    }
}
