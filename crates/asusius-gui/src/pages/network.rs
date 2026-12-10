// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Network monitor page: aggregate physical RX/TX 120 s chart, virtual interface toggle,
//! and per-interface cards with 120 s charts and 6-cell stat grids.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use asusius_sys::sampler::{NetSample, TelemetrySnapshot};
use gtk4::prelude::*;

use crate::charts::{legend_widget, Chart, ChartConfig, ChartSeriesSpec};
use crate::pages::{
    hero_header, monitor_note, monitor_panel, monitor_scroll_page, stat_cell, PageContext,
};
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_bytes, fmt_rate_bps};

struct StatCells {
    flow: gtk4::FlowBox,
    cells: BTreeMap<&'static str, gtk4::Label>,
}

impl StatCells {
    fn new(specs: &[(&'static str, &'static str)]) -> Self {
        let flow = gtk4::FlowBox::new();
        flow.set_selection_mode(gtk4::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_min_children_per_line(2);
        flow.set_max_children_per_line(3);
        flow.set_column_spacing(10);
        flow.set_row_spacing(10);

        let mut cells = BTreeMap::new();
        for &(key, cap) in specs {
            let (bx, val) = stat_cell(cap, "–", None);
            flow.insert(&bx, -1);
            if let Some(child) = bx.parent() {
                child.set_focusable(false);
            }
            cells.insert(key, val);
        }
        Self { flow, cells }
    }

    fn set(&self, key: &str, text: &str) {
        if let Some(lbl) = self.cells.get(key) {
            if lbl.text() != text {
                lbl.set_text(text);
            }
        }
    }
}

struct IfaceCard {
    panel: gtk4::Box,
    chart: Chart,
    stats: StatCells,
}

impl IfaceCard {
    fn new(iface: &str, kind: &str) -> Self {
        let label_kind = if kind.is_empty() { "interface" } else { kind };
        let (panel, _) = monitor_panel(&format!("{iface} · {label_kind}"), None, None);

        let chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 100_000.0,
                unit_suffix: " B/s".into(),
                monitor: true,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Receive", "primary", true, false),
                ChartSeriesSpec::new("Send", "gold", false, false),
            ],
            360,
            110,
        );
        chart.set_formatter(fmt_rate_bps);
        panel.append(chart.widget());

        let stats = StatCells::new(&[
            ("rx", "Receive"),
            ("tx", "Send"),
            ("state", "State"),
            ("rxt", "Received since boot"),
            ("txt", "Sent since boot"),
            ("link", "Link"),
        ]);
        panel.append(&stats.flow);

        Self {
            panel,
            chart,
            stats,
        }
    }

    fn update(&self, n: &NetSample) {
        self.stats.set("rx", &fmt_rate_bps(n.rx_bps));
        self.stats.set("tx", &fmt_rate_bps(n.tx_bps));
        self.stats
            .set("state", if n.link_up { "up" } else { "down" });
        self.stats.set("rxt", &fmt_bytes(n.rx_total_bytes));
        self.stats.set("txt", &fmt_bytes(n.tx_total_bytes));

        let link = match (n.signal_dbm, n.quality_70, n.speed_mbps) {
            (Some(sig), Some(q), _) => format!("{sig} dBm · quality {q}/70"),
            (Some(sig), None, _) => format!("{sig} dBm"),
            (None, Some(q), _) => format!("quality {q}/70"),
            (None, None, Some(spd)) => format!("{spd} Mbit/s"),
            (None, None, None) => "–".into(),
        };
        self.stats.set("link", &link);
    }
}

struct NetworkInner {
    ctx: PageContext,
    sub_lbl: gtk4::Label,
    virtual_chk: gtk4::CheckButton,
    agg_chart: Chart,
    ifaces_flow: gtk4::FlowBox,
    cards: BTreeMap<String, IfaceCard>,
    last_snap: Option<TelemetrySnapshot>,
}

impl NetworkInner {
    fn sync_charts(&self) {
        let store_arc = self.ctx.hub.telemetry_store();
        if let Ok(store) = store_arc.lock() {
            let _ = store.latest_mono_t;
            self.agg_chart
                .sync_from_rings(&[&store.net_rx_total, &store.net_tx_total]);
            for (iface, card) in &self.cards {
                if let (Some(rx_r), Some(tx_r)) = (store.net_rx.get(iface), store.net_tx.get(iface))
                {
                    card.chart.sync_from_rings(&[rx_r, tx_r]);
                }
            }
        };
    }

    fn apply_snapshot(&mut self, snap: &TelemetrySnapshot) {
        let active_names: BTreeSet<String> = snap.net.iter().map(|n| n.iface.clone()).collect();
        let gone: Vec<String> = self
            .cards
            .keys()
            .filter(|k| !active_names.contains(*k))
            .cloned()
            .collect();
        for name in gone {
            if let Some(card) = self.cards.remove(&name) {
                if let Some(parent) = card.panel.parent() {
                    self.ifaces_flow.remove(&parent);
                } else {
                    self.ifaces_flow.remove(&card.panel);
                }
            }
        }

        let show_virtual = self.virtual_chk.is_active();
        let mut n_phys = 0usize;
        let mut tot_rx = 0.0_f64;
        let mut tot_tx = 0.0_f64;

        for n in &snap.net {
            if !n.is_virtual {
                n_phys += 1;
                tot_rx += n.rx_bps;
                tot_tx += n.tx_bps;
            }
            if !self.cards.contains_key(&n.iface) {
                let kind = if n.kind.is_empty() {
                    if n.is_wireless {
                        "wifi"
                    } else if n.is_virtual {
                        "virtual"
                    } else {
                        "ethernet"
                    }
                } else {
                    n.kind.as_str()
                };
                let card = IfaceCard::new(&n.iface, kind);
                self.ifaces_flow.insert(&card.panel, -1);
                if let Some(child) = card.panel.parent() {
                    child.set_focusable(false);
                }
                self.cards.insert(n.iface.clone(), card);
            }
            if let Some(card) = self.cards.get(&n.iface) {
                card.update(n);
                let vis = show_virtual || !n.is_virtual;
                if let Some(child) = card.panel.parent() {
                    child.set_visible(vis);
                } else {
                    card.panel.set_visible(vis);
                }
            }
        }

        let n_virt = snap.net.len().saturating_sub(n_phys);
        self.sub_lbl.set_text(&format!(
            "{n_phys} physical · {n_virt} virtual · receive {} · send {}",
            fmt_rate_bps(tot_rx),
            fmt_rate_bps(tot_tx)
        ));
        self.sync_charts();
    }
}

pub struct NetworkPage {
    root: gtk4::ScrolledWindow,
    header_box: gtk4::Box,
    pills_box: gtk4::Box,
    inner: Rc<RefCell<NetworkInner>>,
}

impl NetworkPage {
    pub fn new(ctx: PageContext) -> Self {
        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 16);

        let (header_box, _title_lbl, sub_lbl, pills_box) = hero_header("Network", "");
        let virtual_chk = gtk4::CheckButton::with_label("Show virtual interfaces");
        virtual_chk.add_css_class("tall-check");
        virtual_chk.set_valign(gtk4::Align::Center);
        virtual_chk.set_active(false);
        pills_box.append(&virtual_chk);
        body.append(&header_box);

        let agg_legend = legend_widget(&[("Receive", "primary", None), ("Send", "gold", None)]);
        let (agg_panel, _) = monitor_panel(
            "All physical interfaces",
            None,
            Some(agg_legend.upcast_ref()),
        );
        let agg_chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 1_000_000.0,
                unit_suffix: " B/s".into(),
                monitor: true,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Receive", "primary", true, false),
                ChartSeriesSpec::new("Send", "gold", false, false),
            ],
            420,
            170,
        );
        agg_chart.set_formatter(fmt_rate_bps);
        agg_panel.append(agg_chart.widget());
        body.append(&agg_panel);

        let ifaces_flow = gtk4::FlowBox::new();
        ifaces_flow.set_selection_mode(gtk4::SelectionMode::None);
        ifaces_flow.set_homogeneous(true);
        ifaces_flow.set_min_children_per_line(1);
        ifaces_flow.set_max_children_per_line(2);
        ifaces_flow.set_column_spacing(14);
        ifaces_flow.set_row_spacing(14);
        body.append(&ifaces_flow);

        body.append(&monitor_note(
            "Rates from /proc/net/dev byte counters. Virtual interfaces (VPN tunnels, bridges, containers) carry traffic that also crosses a physical link, so they are left out of the total.",
        ));

        let inner = Rc::new(RefCell::new(NetworkInner {
            ctx,
            sub_lbl,
            virtual_chk: virtual_chk.clone(),
            agg_chart,
            ifaces_flow,
            cards: BTreeMap::new(),
            last_snap: None,
        }));

        let inner_w = Rc::downgrade(&inner);
        virtual_chk.connect_active_notify(move |_| {
            if let Some(in_rc) = inner_w.upgrade() {
                let mut st = in_rc.borrow_mut();
                if let Some(snap) = st.last_snap.clone() {
                    st.apply_snapshot(&snap);
                }
            }
        });

        inner.borrow().sync_charts();

        Self {
            root: monitor_scroll_page(&body),
            header_box,
            pills_box,
            inner,
        }
    }
}

impl PageWidget for NetworkPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        let mut st = self.inner.borrow_mut();
        st.sync_charts();
        let snap = st
            .last_snap
            .clone()
            .or_else(|| st.ctx.hub.latest_telemetry());
        if let Some(s) = snap {
            st.apply_snapshot(&s);
            st.last_snap = Some(s);
        }
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, _temp_unit: &str) {
        let mut st = self.inner.borrow_mut();
        st.last_snap = Some(snap.clone());
        st.apply_snapshot(snap);
    }

    fn on_breakpoint(&mut self, level: u8) {
        self.header_box.set_orientation(if level >= 2 {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.pills_box.set_halign(if level >= 2 {
            gtk4::Align::Start
        } else {
            gtk4::Align::End
        });
        self.inner
            .borrow()
            .ifaces_flow
            .set_max_children_per_line(if level >= 2 { 1 } else { 2 });
    }

    fn save_state(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "show_virtual": self.inner.borrow().virtual_chk.is_active(),
        }))
    }

    fn restore_state(&mut self, state: serde_json::Value) {
        if let Some(show) = state.get("show_virtual").and_then(|v| v.as_bool()) {
            self.inner.borrow().virtual_chk.set_active(show);
        }
    }
}
