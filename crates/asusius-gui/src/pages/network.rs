// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Network monitor page: live Rx/Tx throughput chart + per-interface cards.

use asusius_sys::sampler::TelemetrySnapshot;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::charts::{Chart, ChartConfig, ChartSeriesSpec};
use crate::pages::{esc, monitor_scroll_page, pill_label, set_pill_tone};
use crate::shell::PageWidget;
use crate::viewmodels::fmt_rate_bps;

pub struct NetworkPage {
    root: gtk4::ScrolledWindow,
    chart: Chart,
    iface_rows: Vec<(adw::ActionRow, gtk4::Label)>,
}

impl Default for NetworkPage {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkPage {
    pub fn new() -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);

        let c_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        c_box.add_css_class("monitor-panel");
        let hdr = gtk4::Label::new(Some("Network Throughput (KiB/s)"));
        hdr.add_css_class("heading");
        hdr.set_xalign(0.0);
        let chart = Chart::new(
            ChartConfig {
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 64.0,
                unit_suffix: " KiB/s".into(),
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Download (Rx)", "sage", true, false),
                ChartSeriesSpec::new("Upload (Tx)", "primary", false, true),
            ],
            420,
            180,
        );
        c_box.append(&hdr);
        c_box.append(chart.widget());
        root_box.append(&c_box);

        let grp = adw::PreferencesGroup::new();
        grp.set_title("Network Interfaces");
        let mut iface_rows = Vec::with_capacity(8);
        for _ in 0..8 {
            let r = adw::ActionRow::new();
            r.set_visible(false);
            let p = pill_label("Down", "dim");
            r.add_suffix(&p);
            grp.add(&r);
            iface_rows.push((r, p));
        }
        root_box.append(&grp);

        Self {
            root: monitor_scroll_page(&root_box),
            chart,
            iface_rows,
        }
    }
}

impl PageWidget for NetworkPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, _temp_unit: &str) {
        let rx_kibs: f64 = snap.net.iter().map(|n| n.rx_bps).sum::<f64>() / 1024.0;
        let tx_kibs: f64 = snap.net.iter().map(|n| n.tx_bps).sum::<f64>() / 1024.0;
        self.chart.push_values(snap.ts, &[rx_kibs, tx_kibs]);

        for (i, (row, pill)) in self.iface_rows.iter().enumerate() {
            if let Some(n) = snap.net.get(i) {
                let kind = if n.is_wireless { "Wi-Fi" } else { "Ethernet" };
                let sig = n
                    .signal_dbm
                    .map(|s| format!(" · {s} dBm"))
                    .unwrap_or_default();
                row.set_title(&esc(&format!("{} ({kind}{sig})", n.iface)));
                row.set_subtitle(&esc(&format!(
                    "Rx {} · Tx {}",
                    fmt_rate_bps(n.rx_bps),
                    fmt_rate_bps(n.tx_bps)
                )));
                set_pill_tone(
                    pill,
                    if n.link_up { "Up" } else { "Down" },
                    if n.link_up { "ok" } else { "dim" },
                );
                row.set_visible(true);
            } else {
                row.set_visible(false);
            }
        }
    }
}
