// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Battery & Health page: charge limits (20–100%), one-shot 100%, UPower history, analytics.

use std::rc::Rc;

use asusius_sys::sampler::TelemetrySnapshot;
use asusius_sys::upower::HistoryRange;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::Meter;
use crate::pages::{
    action_button, clear_pref_group_rows, esc, pill_label, prefs_scroll_page, set_pill_tone,
    PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::fmt_watts;
use crate::widgets::HistoryChart;

pub struct BatteryPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    pct_pill: gtk4::Label,
    hero_row: adw::ActionRow,
    meter: Meter,
    limit_spin: adw::SpinRow,
    health_row: adw::ActionRow,
    cycles_row: adw::ActionRow,
    screen_row: adw::ActionRow,
    profile_row: adw::ActionRow,
    history_chart: HistoryChart,
    hist_err_row: adw::ActionRow,
    dev_grp: adw::PreferencesGroup,
    dev_rows: Vec<gtk4::Widget>,
    cur_range: HistoryRange,
}

impl BatteryPage {
    pub fn new(ctx: PageContext) -> Self {
        // 1. Live Hero & Charge Limit
        let g_bat = adw::PreferencesGroup::new();
        g_bat.set_title(&esc("Battery & Charge Limit"));
        g_bat.set_description(Some(
            "Limiting charge to 60–80% significantly slows lithium-ion cell wear.",
        ));
        let oneshot_btn = action_button("100% Once", "", Some("battery-full-symbolic"));
        oneshot_btn.set_tooltip_text(Some("Charge to 100% Once"));
        let hub_os = Rc::clone(&ctx.hub);
        oneshot_btn.connect_clicked(move |_| hub_os.send(GuiCommand::OneShotFullCharge));
        g_bat.set_header_suffix(Some(&oneshot_btn));

        let hero_row = adw::ActionRow::new();
        hero_row.set_title("Primary Battery");
        hero_row.set_subtitle("Sampling power supply…");
        let pct_pill = pill_label("–", "dim");
        hero_row.add_suffix(&pct_pill);
        g_bat.add(&hero_row);

        let meter = Meter::new(360, 8);
        g_bat.add(meter.widget());

        let presets_row = adw::ActionRow::new();
        presets_row.set_title("Charge Limit Presets");
        presets_row.set_subtitle("Long life (60%), Daily travel (80%), Full trip (100%)");
        g_bat.add(&presets_row);

        let preset_box = gtk4::FlowBox::new();
        preset_box.set_selection_mode(gtk4::SelectionMode::None);
        preset_box.set_min_children_per_line(1);
        preset_box.set_max_children_per_line(3);
        preset_box.set_column_spacing(6);
        preset_box.set_row_spacing(6);
        preset_box.set_margin_top(6);
        preset_box.set_margin_bottom(6);
        let limit_spin = adw::SpinRow::with_range(20.0, 100.0, 1.0);
        limit_spin.set_title("Custom Charge Limit (%)");
        limit_spin.set_value(80.0);

        for pct in [60i64, 80, 100] {
            let b = action_button(&format!("{pct}% Preset"), "", None);
            let hub_p = Rc::clone(&ctx.hub);
            b.connect_clicked(glib::clone!(
                #[weak]
                limit_spin,
                move |_| {
                    limit_spin.set_value(pct as f64);
                    hub_p.send(GuiCommand::SetChargeLimit(pct));
                }
            ));
            preset_box.insert(&b, -1);
        }
        g_bat.add(&preset_box);

        let apply_lim = action_button("Apply", "suggested-action", None);
        let hub_l = Rc::clone(&ctx.hub);
        apply_lim.connect_clicked(glib::clone!(
            #[weak]
            limit_spin,
            move |_| {
                hub_l.send(GuiCommand::SetChargeLimit(limit_spin.value().round() as i64));
            }
        ));
        limit_spin.add_suffix(&apply_lim);
        g_bat.add(&limit_spin);

        // 2. Power History
        let g_hist = adw::PreferencesGroup::new();
        g_hist.set_title("UPower Battery History");
        let range_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        range_box.add_css_class("linked");
        range_box.set_halign(gtk4::Align::End);
        range_box.set_margin_bottom(8);
        let mut first_r: Option<gtk4::ToggleButton> = None;
        for (idx, (lbl, rng)) in [
            ("1h", HistoryRange::H1),
            ("6h", HistoryRange::H6),
            ("24h", HistoryRange::H24),
            ("7d", HistoryRange::D7),
        ]
        .into_iter()
        .enumerate()
        {
            let tb = gtk4::ToggleButton::with_label(lbl);
            if idx == 2 {
                tb.set_active(true);
            }
            if let Some(ref g) = first_r {
                tb.set_group(Some(g));
            } else {
                first_r = Some(tb.clone());
            }
            let hub_h = Rc::clone(&ctx.hub);
            tb.connect_toggled(move |b| {
                if b.is_active() {
                    hub_h.send(GuiCommand::FetchUPowerHistory(rng));
                }
            });
            range_box.append(&tb);
        }
        g_hist.add(&range_box);

        let history_chart = HistoryChart::new();
        g_hist.add(history_chart.widget());
        let hist_err_row = adw::ActionRow::new();
        hist_err_row.set_visible(false);
        g_hist.add(&hist_err_row);

        // 3. Health & Power Analytics
        let g_an = adw::PreferencesGroup::new();
        g_an.set_title(&esc("Battery Health & Power Analytics"));
        let health_row = adw::ActionRow::new();
        health_row.set_title(&esc("Capacity & Wear"));
        let cycles_row = adw::ActionRow::new();
        cycles_row.set_title(&esc("Cycles & Design Margin"));
        let screen_row = adw::ActionRow::new();
        screen_row.set_title("Screen-on Time Estimates");
        let profile_row = adw::ActionRow::new();
        profile_row.set_title("Average Discharge by Profile");
        for r in [&health_row, &cycles_row, &screen_row, &profile_row] {
            g_an.add(r);
        }

        // 4. Peripheral UPower devices
        let dev_grp = adw::PreferencesGroup::new();
        dev_grp.set_title("Other Power Devices");

        Self {
            root: prefs_scroll_page(&[&g_bat, &g_hist, &g_an, &dev_grp]),
            ctx,
            pct_pill,
            hero_row,
            meter,
            limit_spin,
            health_row,
            cycles_row,
            screen_row,
            profile_row,
            history_chart,
            hist_err_row,
            dev_grp,
            dev_rows: Vec::new(),
            cur_range: HistoryRange::H24,
        }
    }
}

impl PageWidget for BatteryPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ctx
            .hub
            .send(GuiCommand::FetchUPowerHistory(self.cur_range));
        self.ctx.hub.send(GuiCommand::FetchBatteryAnalytics);
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, _temp_unit: &str) {
        let pct = snap.battery.percent.unwrap_or(0);
        let status = snap.battery.status.as_deref().unwrap_or("–");
        let volt = snap
            .battery
            .voltage_v
            .map(|v| format!("{v:.2} V"))
            .unwrap_or_else(|| "–".into());
        self.hero_row.set_subtitle(&format!(
            "{status} · {} · {volt} · {}",
            fmt_watts(snap.battery.power_w),
            if snap.battery.on_ac == Some(true) {
                "AC connected"
            } else {
                "On battery"
            }
        ));
        set_pill_tone(
            &self.pct_pill,
            &format!("{pct}%"),
            if pct <= 15 { "err" } else { "ok" },
        );
        self.meter.set_fraction(f64::from(pct) / 100.0, pct <= 15);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::UPowerLoaded {
                devices,
                series,
                range,
                err,
            } => {
                self.cur_range = *range;
                self.history_chart.set_series(series.clone());
                if let Some(ref msg) = err {
                    self.hist_err_row.set_title("UPower history notice");
                    self.hist_err_row.set_subtitle(&esc(msg));
                    self.hist_err_row.set_visible(true);
                } else {
                    self.hist_err_row.set_visible(false);
                }
                clear_pref_group_rows(&self.dev_grp, &mut self.dev_rows);
                for d in devices.iter().filter(|d| d.is_present).take(10) {
                    let r = adw::ActionRow::new();
                    r.set_title(&esc(if d.model.is_empty() {
                        &d.native_path
                    } else {
                        &d.model
                    }));
                    r.set_subtitle(&esc(&format!("{} · {}", d.vendor, d.state)));
                    if let Some(p) = d.percentage {
                        r.add_suffix(&pill_label(&format!("{p:.0}%"), "dim"));
                    }
                    let w: gtk4::Widget = r.upcast();
                    self.dev_grp.add(&w);
                    self.dev_rows.push(w);
                }
            }
            GuiEvent::BatteryAnalyticsLoaded { health, summary } => {
                if let Some(lim) = health.charge_limit {
                    self.limit_spin.set_value(lim as f64);
                }
                let wear_str = format!(
                    "Wear {:.1}% · {} cycle(s)",
                    health.wear_pct.unwrap_or(0.0),
                    health
                        .cycle_count
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "–".into())
                );
                self.health_row.set_subtitle(&esc(&wear_str));
                self.cycles_row.set_subtitle(&esc(&format!(
                    "Full {:.1} Wh / Design {:.1} Wh · Health {:.1}%",
                    health.energy_full_wh.unwrap_or(0.0),
                    health.energy_full_design_wh.unwrap_or(0.0),
                    health.health_pct.unwrap_or(100.0)
                )));
                let ests: Vec<String> = summary
                    .screen_on_estimates
                    .iter()
                    .take(3)
                    .map(|e| {
                        format!(
                            "{}: ~{:.1}h",
                            e.workload,
                            e.estimated_hours_from_full
                                .or(e.estimated_hours_at_current)
                                .unwrap_or(0.0)
                        )
                    })
                    .collect();
                let screen_txt = if ests.is_empty() {
                    "Need more discharging telemetry samples".to_string()
                } else {
                    ests.join(" · ")
                };
                self.screen_row.set_subtitle(&esc(&screen_txt));
                let profs: Vec<String> = summary
                    .by_profile
                    .iter()
                    .map(|p| format!("{}: {:.1} W avg ({})", p.key, p.avg_watts, p.sample_count))
                    .collect();
                let prof_txt = if profs.is_empty() {
                    "No per-profile discharge segments recorded yet".to_string()
                } else {
                    profs.join(" · ")
                };
                self.profile_row.set_subtitle(&esc(&prof_txt));
            }
            _ => {}
        }
    }
}
