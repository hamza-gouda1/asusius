// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Display control page: built-in/primary resolution & linked refresh-rate bar
//! with Undo toast action, canonical `panel_overdrive` switch, and VRR guidance.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_core::config::{config_path, AppConfig, ConfigPatch, DisplayAutoConfig};
use asusius_sys::display::{DisplayState, MonitorInfo};
use gtk4::gio;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{action_button, esc, info_row, prefs_scroll_page, PageContext};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;

const MUTTER_SCHEMA: &str = "org.gnome.mutter";
const MUTTER_EXP_KEY: &str = "experimental-features";
const MUTTER_VRR_FLAG: &str = "variable-refresh-rate";

fn is_internal_connector(connector: &str) -> bool {
    let low = connector.trim().to_ascii_lowercase();
    low.starts_with("edp") || low.starts_with("lvds") || low.starts_with("dsi")
}

fn is_generic_vendor_name(name: &str, connector: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(connector.trim()) {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    matches!(low.as_str(), "unknown" | "generic" | "metavendor")
        || low.starts_with("metavendor ")
        || low.starts_with("generic ")
        || low.starts_with("unknown ")
}

/// Clean heading for a display group, avoiding internal fallback names such as
/// `MetaVendor` or `Unknown` on laptop panels.
pub fn clean_monitor_title(m: &MonitorInfo) -> String {
    let name = m.display_name.trim();
    let generic = is_generic_vendor_name(name, &m.connector);
    if m.is_builtin || (is_internal_connector(&m.connector) && generic) {
        "Built-in display".into()
    } else if generic {
        m.connector.clone()
    } else {
        name.into()
    }
}

pub fn monitor_dropdown_label(m: &MonitorInfo) -> String {
    let base = if m.is_builtin {
        format!("Built-in display ({})", m.connector)
    } else {
        let name = m.display_name.trim();
        if name.is_empty() || name == m.connector {
            m.connector.clone()
        } else {
            format!("{name} ({})", m.connector)
        }
    };
    if m.is_primary && !m.is_builtin {
        format!("{base} · Primary")
    } else {
        base
    }
}

pub fn toggle_mutter_feature(current: &[String], feature: &str, enable: bool) -> Vec<String> {
    let mut out: Vec<String> = current
        .iter()
        .filter(|s| s.as_str() != feature)
        .cloned()
        .collect();
    if enable {
        out.push(feature.to_string());
    }
    out
}

fn mutter_vrr_settings() -> Option<gio::Settings> {
    let src = gio::SettingsSchemaSource::default()?;
    let schema = src.lookup(MUTTER_SCHEMA, true)?;
    if !schema.has_key(MUTTER_EXP_KEY) {
        return None;
    }
    Some(gio::Settings::new_full(
        &schema,
        None::<&gio::SettingsBackend>,
        None,
    ))
}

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
    monitor_row: adw::ComboRow,
    res_val: gtk4::Label,
    rate_row: adw::PreferencesRow,
    rate_body: gtk4::Box,
    rate_box: gtk4::Box,
    overdrive_row: adw::SwitchRow,
    msg_row: adw::ActionRow,
    vrr_row: adw::ActionRow,
    vrr_switch: adw::SwitchRow,
    auto_sw: adw::SwitchRow,
    ac_rate_row: adw::ComboRow,
    bat_rate_row: adw::ComboRow,

    last_state: RefCell<Option<DisplayState>>,
    selected_connector: RefCell<Option<String>>,
    monitor_connectors: RefCell<Vec<String>>,
    rate_connector: RefCell<Option<String>>,
    rate_sig: RefCell<Vec<String>>,
    rate_btns: RefCell<Vec<gtk4::ToggleButton>>,
    rate_options: RefCell<Vec<Option<f64>>>,
    auto_cfg: RefCell<DisplayAutoConfig>,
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

        let monitor_row = adw::ComboRow::new();
        monitor_row.set_title(&esc("Display"));
        monitor_row.set_subtitle(&esc("Choose which connected monitor to adjust"));
        monitor_row.set_visible(false);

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

        panel_grp.add(&monitor_row);
        panel_grp.add(&res_row);
        panel_grp.add(&rate_row);
        panel_grp.add(&overdrive_row);
        panel_grp.add(&msg_row);

        let auto_grp = adw::PreferencesGroup::new();
        auto_grp.set_title("Automatic refresh rate");
        auto_grp.set_description(Some(
            "Automatically change your built-in display refresh rate when switching between charger and battery.",
        ));
        let auto_cfg = AppConfig::load(Some(&config_path()))
            .map(|c| c.display)
            .unwrap_or_default();

        let auto_sw = adw::SwitchRow::new();
        auto_sw.set_title("Switch refresh rate on power change");
        auto_sw.set_subtitle(
            "Lets lower-priority power rules follow your AC and battery preferences.",
        );
        auto_sw.set_active(auto_cfg.enabled);

        let ac_rate_row = adw::ComboRow::new();
        ac_rate_row.set_title("On AC power");
        ac_rate_row.set_model(Some(&gtk4::StringList::new(&["Unchanged"])));
        ac_rate_row.set_sensitive(auto_cfg.enabled);

        let bat_rate_row = adw::ComboRow::new();
        bat_rate_row.set_title("On battery");
        bat_rate_row.set_model(Some(&gtk4::StringList::new(&["Unchanged"])));
        bat_rate_row.set_sensitive(auto_cfg.enabled);

        auto_grp.add(&auto_sw);
        auto_grp.add(&ac_rate_row);
        auto_grp.add(&bat_rate_row);

        let vrr_grp = adw::PreferencesGroup::new();
        vrr_grp.set_title("Variable refresh rate");
        let vrr_switch = adw::SwitchRow::new();
        vrr_switch.set_title(&esc("Variable refresh rate"));
        vrr_switch.set_subtitle_lines(0);
        vrr_switch.set_visible(false);
        let vrr_row = info_row(
            "Enable in desktop settings",
            "On GNOME 46+, enable variable refresh rate in Settings › Displays; on KDE Plasma, Sway, or Hyprland enable Adaptive Sync in your compositor settings.",
            "preferences-desktop-display-symbolic",
        );
        vrr_grp.add(&vrr_switch);
        vrr_grp.add(&vrr_row);

        let root = prefs_scroll_page(&[&panel_grp, &auto_grp, &vrr_grp]);

        let ui = Rc::new(UiRefs {
            ctx,
            panel_grp,
            monitor_row: monitor_row.clone(),
            res_val,
            rate_row,
            rate_body,
            rate_box,
            overdrive_row: overdrive_row.clone(),
            msg_row,
            vrr_row,
            vrr_switch: vrr_switch.clone(),
            auto_sw: auto_sw.clone(),
            ac_rate_row: ac_rate_row.clone(),
            bat_rate_row: bat_rate_row.clone(),
            last_state: RefCell::new(None),
            selected_connector: RefCell::new(None),
            monitor_connectors: RefCell::new(Vec::new()),
            rate_connector: RefCell::new(None),
            rate_sig: RefCell::new(Vec::new()),
            rate_btns: RefCell::new(Vec::new()),
            rate_options: RefCell::new(vec![None]),
            auto_cfg: RefCell::new(auto_cfg),
            quiet: Cell::new(false),
            last_od: Cell::new(None),
            od_write_pending: Cell::new(None),
            pending_rate_undo: RefCell::new(None),
        });

        let ui_auto_sw = Rc::downgrade(&ui);
        auto_sw.connect_active_notify(move |sw| {
            let Some(u) = ui_auto_sw.upgrade() else {
                return;
            };
            if u.quiet.get() {
                return;
            }
            let enabled = sw.is_active();
            u.ac_rate_row.set_sensitive(enabled);
            u.bat_rate_row.set_sensitive(enabled);
            if enabled {
                let opts = u.rate_options.borrow().clone();
                let (ac_none, bat_none) = {
                    let cur = u.auto_cfg.borrow();
                    (cur.ac_hz.is_none(), cur.battery_hz.is_none())
                };
                if ac_none && bat_none && opts.len() >= 3 {
                    let high_idx = 1u32;
                    let low_idx = (opts.len() - 1) as u32;
                    u.quiet.set(true);
                    u.ac_rate_row.set_selected(high_idx);
                    u.bat_rate_row.set_selected(low_idx);
                    u.quiet.set(false);
                }
            }
            save_display_auto_cfg(&u);
        });
        let ui_ac = Rc::downgrade(&ui);
        ac_rate_row.connect_selected_notify(move |_| {
            let Some(u) = ui_ac.upgrade() else { return };
            if !u.quiet.get() {
                save_display_auto_cfg(&u);
            }
        });
        let ui_bat = Rc::downgrade(&ui);
        bat_rate_row.connect_selected_notify(move |_| {
            let Some(u) = ui_bat.upgrade() else { return };
            if !u.quiet.get() {
                save_display_auto_cfg(&u);
            }
        });

        let ui_mon = Rc::downgrade(&ui);
        monitor_row.connect_selected_notify(move |dd| {
            let Some(u) = ui_mon.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let idx = dd.selected() as usize;
            let conn = u.monitor_connectors.borrow().get(idx).cloned();
            if let Some(c) = conn {
                *u.selected_connector.borrow_mut() = Some(c);
                if let Some(st) = u.last_state.borrow().clone() {
                    apply_display_state(&u, &st);
                }
            }
        });

        let ui_vrr = Rc::downgrade(&ui);
        vrr_switch.connect_active_notify(move |sw| {
            let Some(u) = ui_vrr.upgrade() else { return };
            if u.quiet.get() {
                return;
            }
            let enable = sw.is_active();
            let Some(gs) = mutter_vrr_settings() else {
                return;
            };
            let cur: Vec<String> = gs
                .strv(MUTTER_EXP_KEY)
                .into_iter()
                .map(|s| s.to_string())
                .collect();
            let next = toggle_mutter_feature(&cur, MUTTER_VRR_FLAG, enable);
            let refs: Vec<&str> = next.iter().map(String::as_str).collect();
            match gs.set_strv(MUTTER_EXP_KEY, refs) {
                Ok(()) => {
                    let msg = if enable {
                        "GNOME VRR enabled — choose Variable Refresh Rate in Settings › Displays"
                    } else {
                        "GNOME VRR experimental feature disabled"
                    };
                    (u.ctx.toast)(msg);
                }
                Err(e) => {
                    u.quiet.set(true);
                    sw.set_active(!enable);
                    u.quiet.set(false);
                    (u.ctx.toast)(&format!("Could not update GNOME VRR setting: {e}"));
                }
            }
        });

        sync_vrr_controls(&ui, None);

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

fn selected_auto_hz(row: &adw::ComboRow, opts: &[Option<f64>]) -> Option<f64> {
    opts.get(row.selected() as usize).copied().flatten()
}

fn save_display_auto_cfg(ui: &UiRefs) {
    let opts = ui.rate_options.borrow();
    let prev = ui.auto_cfg.borrow().clone();
    let target_conn = ui
        .last_state
        .borrow()
        .as_ref()
        .and_then(pick_primary_monitor)
        .map(|m| m.connector.clone())
        .or_else(|| prev.connector.clone());
    let next = DisplayAutoConfig {
        enabled: ui.auto_sw.is_active(),
        connector: target_conn,
        ac_hz: selected_auto_hz(&ui.ac_rate_row, &opts),
        battery_hz: selected_auto_hz(&ui.bat_rate_row, &opts),
    };
    *ui.auto_cfg.borrow_mut() = next.clone();
    ui.ctx.hub.send(GuiCommand::PatchAppConfig {
        patch: ConfigPatch::SetDisplayAuto {
            expected: Some(prev),
            value: next,
        },
        reload_daemon: true,
    });
}

fn sync_display_auto_controls(ui: &UiRefs, state: &DisplayState) {
    if let Ok(cfg) = AppConfig::load(Some(&config_path())) {
        *ui.auto_cfg.borrow_mut() = cfg.display;
    }
    let cfg = ui.auto_cfg.borrow().clone();
    let mon = pick_primary_monitor(state);
    let mut labels: Vec<String> = vec!["Unchanged".into()];
    let mut opts: Vec<Option<f64>> = vec![None];
    if let Some(m) = mon {
        for mode in m.refresh_options() {
            labels.push(mode.label());
            opts.push(Some(mode.refresh_hz));
        }
    }
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let find_idx = |want: Option<f64>| -> u32 {
        want.and_then(|hz| {
            opts.iter()
                .position(|o| o.is_some_and(|v| (v - hz).abs() < 0.25))
        })
        .unwrap_or(0) as u32
    };
    let ac_idx = find_idx(cfg.ac_hz);
    let bat_idx = find_idx(cfg.battery_hz);
    *ui.rate_options.borrow_mut() = opts;
    ui.quiet.set(true);
    ui.auto_sw.set_active(cfg.enabled);
    ui.ac_rate_row
        .set_model(Some(&gtk4::StringList::new(&label_refs)));
    ui.bat_rate_row
        .set_model(Some(&gtk4::StringList::new(&label_refs)));
    ui.ac_rate_row.set_selected(ac_idx);
    ui.bat_rate_row.set_selected(bat_idx);
    ui.ac_rate_row.set_sensitive(cfg.enabled);
    ui.bat_rate_row.set_sensitive(cfg.enabled);
    ui.quiet.set(false);
}

fn sync_vrr_controls(ui: &UiRefs, mon_vrr_supported: Option<bool>) {
    if let Some(gs) = mutter_vrr_settings() {
        let enabled = gs
            .strv(MUTTER_EXP_KEY)
            .iter()
            .any(|s| s.as_str() == MUTTER_VRR_FLAG);
        ui.quiet.set(true);
        ui.vrr_switch.set_active(enabled);
        ui.quiet.set(false);
        let sub = match mon_vrr_supported {
            Some(true) => "Supported by this display. Turning this on exposes variable refresh rate in GNOME Settings › Displays.",
            Some(false) => "This panel did not report support, but enabling this exposes variable refresh rate in GNOME Settings › Displays.",
            None => "Exposes variable refresh rate in GNOME Settings › Displays.",
        };
        ui.vrr_switch.set_subtitle(&esc(sub));
        ui.vrr_switch.set_visible(true);
        ui.vrr_row.set_visible(false);
    } else {
        ui.vrr_switch.set_visible(false);
        ui.vrr_row.set_visible(true);
    }
}

fn apply_display_state(ui: &Rc<UiRefs>, state: &DisplayState) {
    ui.msg_row.set_visible(false);
    ui.msg_row.set_tooltip_text(None);
    *ui.last_state.borrow_mut() = Some(state.clone());
    sync_display_auto_controls(ui, state);

    if state.monitors.len() > 1 {
        let labels: Vec<String> = state.monitors.iter().map(monitor_dropdown_label).collect();
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let conns: Vec<String> = state.monitors.iter().map(|m| m.connector.clone()).collect();
        let cur_conn = ui.selected_connector.borrow().clone();
        let sel_idx = cur_conn
            .as_deref()
            .and_then(|c| conns.iter().position(|x| x == c))
            .or_else(|| {
                pick_primary_monitor(state)
                    .and_then(|pm| conns.iter().position(|x| x == &pm.connector))
            })
            .unwrap_or(0);
        *ui.monitor_connectors.borrow_mut() = conns;
        ui.quiet.set(true);
        ui.monitor_row
            .set_model(Some(&gtk4::StringList::new(&label_refs)));
        ui.monitor_row.set_selected(sel_idx as u32);
        ui.quiet.set(false);
        ui.monitor_row.set_visible(true);
    } else {
        ui.monitor_row.set_visible(false);
        ui.monitor_connectors.borrow_mut().clear();
    }

    let sel_conn = ui.selected_connector.borrow().clone();
    let mon_opt = sel_conn
        .as_deref()
        .and_then(|c| state.monitors.iter().find(|m| m.connector == c))
        .or_else(|| pick_primary_monitor(state));

    let Some(mon) = mon_opt else {
        clear_rate_box(&ui.rate_box);
        ui.rate_sig.borrow_mut().clear();
        ui.rate_btns.borrow_mut().clear();
        *ui.rate_connector.borrow_mut() = None;
        ui.rate_row.set_sensitive(false);
        ui.res_val.set_text("–");
        sync_vrr_controls(ui, None);
        return;
    };
    *ui.selected_connector.borrow_mut() = Some(mon.connector.clone());

    let Some(cur) = mon.current_mode() else {
        clear_rate_box(&ui.rate_box);
        ui.rate_sig.borrow_mut().clear();
        ui.rate_btns.borrow_mut().clear();
        *ui.rate_connector.borrow_mut() = None;
        ui.rate_row.set_sensitive(false);
        ui.res_val.set_text("–");
        sync_vrr_controls(ui, Some(mon.vrr_supported));
        return;
    };

    ui.panel_grp.set_title(&esc(&clean_monitor_title(mon)));
    ui.res_val
        .set_text(&format!("{} × {}", cur.width, cur.height));

    let opts = mon.refresh_options();
    let new_sig: Vec<String> = opts.iter().map(|m| m.label()).collect();
    let same_buttons = ui.rate_connector.borrow().as_deref() == Some(mon.connector.as_str())
        && *ui.rate_sig.borrow() == new_sig
        && ui.rate_btns.borrow().len() == opts.len();

    ui.quiet.set(true);
    if same_buttons {
        let btns = ui.rate_btns.borrow();
        for (btn, mode) in btns.iter().zip(opts.iter()) {
            btn.set_active(mode.is_current);
        }
    } else {
        clear_rate_box(&ui.rate_box);
        let mut first: Option<gtk4::ToggleButton> = None;
        let mut rebuilt = Vec::with_capacity(opts.len());
        let multiple = opts.len() >= 2;
        let last_idx = opts.len().saturating_sub(1);
        for (idx, mode) in opts.into_iter().enumerate() {
            let lbl = mode.label();
            let b = gtk4::ToggleButton::new();
            let semantic = if multiple && idx == 0 && mode.refresh_hz <= 60.5 {
                Some((
                    "power-profile-power-saver-symbolic",
                    "Battery-saving refresh rate",
                ))
            } else if multiple && idx == last_idx && mode.refresh_hz >= 119.5 {
                Some(("video-display-symbolic", "Smooth high refresh rate"))
            } else {
                None
            };
            if let Some((icon_name, tip)) = semantic {
                let inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                inner.set_halign(gtk4::Align::Center);
                inner.set_valign(gtk4::Align::Center);
                let ico = gtk4::Image::from_icon_name(icon_name);
                ico.set_pixel_size(14);
                let txt = gtk4::Label::new(Some(&lbl));
                inner.append(&ico);
                inner.append(&txt);
                b.set_child(Some(&inner));
                b.set_tooltip_text(Some(tip));
            } else {
                b.set_label(&lbl);
            }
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
            let fallback_prev_hz = cur.refresh_hz;
            let new_lbl = lbl;
            b.connect_toggled(move |btn| {
                let Some(u) = ui_p.upgrade() else { return };
                if u.quiet.get() || !btn.is_active() {
                    return;
                }
                let Some(st) = u.last_state.borrow().clone() else {
                    return;
                };
                let prev_hz = st
                    .monitors
                    .iter()
                    .find(|m| m.connector == conn)
                    .and_then(|m| m.current_mode())
                    .map(|m| m.refresh_hz)
                    .unwrap_or(fallback_prev_hz);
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
            rebuilt.push(b);
        }
        *ui.rate_connector.borrow_mut() = Some(mon.connector.clone());
        *ui.rate_sig.borrow_mut() = new_sig;
        *ui.rate_btns.borrow_mut() = rebuilt;
    }
    ui.quiet.set(false);
    ui.rate_row.set_sensitive(true);

    ui.vrr_row.set_title(&esc(if mon.vrr_supported {
        "Supported by this panel"
    } else {
        "Enable in desktop settings"
    }));
    sync_vrr_controls(ui, Some(mon.vrr_supported));
}

impl PageWidget for DisplayPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        sync_vrr_controls(&self.ui, None);
        self.ui.ctx.hub.send(GuiCommand::FetchDisplayState);
        self.ui.ctx.hub.send(GuiCommand::FetchPanelOverdrive);
    }

    fn on_refresh(&mut self) {
        self.on_shown();
    }

    fn on_breakpoint(&mut self, level: u8) {
        let stacked = level >= 1;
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

#[cfg(test)]
mod tests {
    use super::clean_monitor_title;
    use asusius_sys::display::MonitorInfo;

    fn sample_monitor(connector: &str, display_name: &str, is_builtin: bool) -> MonitorInfo {
        MonitorInfo {
            connector: connector.into(),
            vendor: String::new(),
            product: String::new(),
            serial: String::new(),
            display_name: display_name.into(),
            is_builtin,
            is_primary: is_builtin,
            scale: 1.0,
            transform: 0,
            x: 0,
            y: 0,
            vrr_supported: false,
            modes: Vec::new(),
        }
    }

    #[test]
    fn clean_monitor_title_maps_generic_vendors_on_internal_panels() {
        assert_eq!(
            clean_monitor_title(&sample_monitor("eDP-1", "MetaVendor", false)),
            "Built-in display"
        );
        assert_eq!(
            clean_monitor_title(&sample_monitor("eDP-1", "Unknown", false)),
            "Built-in display"
        );
        assert_eq!(
            clean_monitor_title(&sample_monitor("LVDS-1", "Generic", false)),
            "Built-in display"
        );
        assert_eq!(
            clean_monitor_title(&sample_monitor("eDP-1", "", false)),
            "Built-in display"
        );
        assert_eq!(
            clean_monitor_title(&sample_monitor("eDP-1", "BOE 16\" 165Hz", true)),
            "Built-in display"
        );
        assert_eq!(
            clean_monitor_title(&sample_monitor("DP-1", "Dell U2723QE", false)),
            "Dell U2723QE"
        );
        assert_eq!(
            clean_monitor_title(&sample_monitor("DP-1", "MetaVendor", false)),
            "DP-1"
        );
    }
}
