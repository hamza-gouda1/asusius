// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Network monitor page: aggregate physical RX/TX 120 s chart, virtual interface toggle,
//! and per-interface cards with 120 s charts and 6-cell stat grids.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use asusius_sys::sampler::{NetSample, TelemetrySnapshot};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::chartmath::AxisScaleKind;
use crate::charts::{
    legend_swatch_style, legend_widget, rounded_rect, Chart, ChartConfig, ChartSeriesSpec,
};
use crate::pages::{
    a11y_name, esc, hero_header, monitor_note, monitor_panel, monitor_scroll_page, stat_strip,
    PageContext,
};
use crate::shell::PageWidget;
use crate::theme::{connect_style_redraw, palette};
use crate::viewmodels::{fmt_bytes, fmt_rate_bits, fmt_rate_bps};

pub fn friendly_iface_title(n: &NetSample) -> &'static str {
    if n.is_virtual || n.kind.eq_ignore_ascii_case("virtual") {
        "Virtual"
    } else if n.is_wireless || n.kind.eq_ignore_ascii_case("wifi") {
        "Wi-Fi"
    } else {
        "Ethernet"
    }
}

pub fn show_aggregate_panel(active_phys_count: usize) -> bool {
    active_phys_count >= 2
}

pub fn wifi_signal_bars(signal_dbm: Option<i32>, quality_70: Option<u32>) -> u8 {
    if let Some(dbm) = signal_dbm {
        if dbm >= -55 {
            4
        } else if dbm >= -67 {
            3
        } else if dbm >= -75 {
            2
        } else {
            1
        }
    } else if let Some(q) = quality_70 {
        if q >= 55 {
            4
        } else if q >= 40 {
            3
        } else if q >= 25 {
            2
        } else {
            1
        }
    } else {
        0
    }
}

fn make_wifi_signal_widget(bars: Rc<Cell<u8>>) -> gtk4::DrawingArea {
    let area = gtk4::DrawingArea::new();
    area.set_content_width(22);
    area.set_content_height(14);
    area.set_valign(gtk4::Align::Center);
    area.set_focusable(false);
    connect_style_redraw(&area);
    area.set_draw_func(move |_, cr, w, h| {
        let active = bars.get().min(4);
        let pal = palette();
        let bar_w = 3.5_f64;
        let gap = 2.0_f64;
        let total_w = 4.0 * bar_w + 3.0 * gap;
        let start_x = ((w as f64) - total_w).max(0.0) * 0.5;
        let base_y = (h as f64) - 1.0;
        let heights = [4.0_f64, 6.5, 9.5, 12.0];
        let active_col = match active {
            3 | 4 => pal.fill,
            2 => pal.gold,
            _ => pal.rose,
        };
        for (i, bh) in heights.iter().enumerate() {
            let x = start_x + (i as f64) * (bar_w + gap);
            let y = base_y - bh;
            rounded_rect(cr, x, y, bar_w, *bh, 1.0);
            if (i as u8) < active {
                cr.set_source_rgba(active_col.r, active_col.g, active_col.b, 0.94);
            } else {
                cr.set_source_rgba(pal.grid.r, pal.grid.g, pal.grid.b, 0.28);
            }
            let _ = cr.fill();
        }
    });
    area
}

struct IfaceCard {
    panel: gtk4::Box,
    is_virtual: bool,
    rates_row: gtk4::Box,
    rx_big: gtk4::Label,
    tx_big: gtk4::Label,
    chart: Chart,
    strip_vals: Vec<gtk4::Label>,
    signal_indicator: Option<(gtk4::DrawingArea, Rc<Cell<u8>>)>,
}

fn format_net_rate(bps: f64, use_bits: bool) -> String {
    if use_bits {
        fmt_rate_bits(bps)
    } else {
        fmt_rate_bps(bps)
    }
}

impl IfaceCard {
    fn new(n: &NetSample, use_bits: bool) -> Self {
        let title = friendly_iface_title(n);
        let is_wifi = n.is_wireless || n.kind.eq_ignore_ascii_case("wifi");
        let raw_lbl = gtk4::Label::new(Some(&n.iface));
        raw_lbl.add_css_class("dim-label");
        raw_lbl.add_css_class("numeric");
        raw_lbl.set_valign(gtk4::Align::Center);
        let hdr_suffix = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        hdr_suffix.set_valign(gtk4::Align::Center);
        let signal_indicator = if is_wifi {
            let bars = Rc::new(Cell::new(wifi_signal_bars(n.signal_dbm, n.quality_70)));
            let da = make_wifi_signal_widget(Rc::clone(&bars));
            hdr_suffix.append(&da);
            Some((da, bars))
        } else {
            None
        };
        hdr_suffix.append(&raw_lbl);
        let (panel, _) = monitor_panel(title, None, Some(hdr_suffix.upcast_ref()));

        // Paired ↑ / ↓ live rates directly above chart
        let rates_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 16);
        rates_row.set_homogeneous(true);

        let make_rate_col = |caption: &str,
                             role: &'static str,
                             pat: Option<&'static [f64]>,
                             filled: bool,
                             primary: bool|
         -> (gtk4::Box, gtk4::Label) {
            let col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
            col.set_valign(gtk4::Align::End);
            let cap_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            cap_row.append(&legend_swatch_style(role, pat, filled));
            let cap = gtk4::Label::new(Some(caption));
            cap.add_css_class("hero-kpi-label");
            cap.set_xalign(0.0);
            cap_row.append(&cap);
            let val = gtk4::Label::new(Some("–"));
            val.add_css_class(if primary {
                "hero-kpi-primary"
            } else {
                "hero-kpi-secondary"
            });
            val.add_css_class("numeric");
            val.set_xalign(0.0);
            val.set_wrap(true);
            val.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
            col.append(&cap_row);
            col.append(&val);
            (col, val)
        };
        let (rx_col, rx_big) = make_rate_col("Receive", "primary", None, true, true);
        let (tx_col, tx_big) = make_rate_col("Send", "gold", Some(&[5.0, 3.0]), false, false);
        rates_row.append(&rx_col);
        rates_row.append(&tx_col);
        panel.append(&rates_row);

        let chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: if use_bits { 125_000.0 } else { 65_536.0 },
                unit_suffix: if use_bits {
                    " b/s".into()
                } else {
                    " B/s".into()
                },
                monitor: true,
                scale_kind: if use_bits {
                    AxisScaleKind::DecimalBits
                } else {
                    AxisScaleKind::BinaryBytes
                },
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Receive", "primary", true, false),
                ChartSeriesSpec::new("Send", "gold", false, false).with_pattern(vec![5.0, 3.0]),
            ],
            360,
            110,
        );
        chart.set_formatter(if use_bits {
            fmt_rate_bits
        } else {
            fmt_rate_bps
        });
        panel.append(chart.widget());

        let (strip, strip_vals) = stat_strip(
            &[
                ("Link", "–"),
                ("Received since boot", "–"),
                ("Sent since boot", "–"),
            ],
            1,
            3,
        );
        panel.append(&strip);

        Self {
            panel,
            is_virtual: n.is_virtual,
            rates_row,
            rx_big,
            tx_big,
            chart,
            strip_vals,
            signal_indicator,
        }
    }

    fn apply_breakpoint(&self, level: u8) {
        let stacked = level >= 2;
        self.rates_row.set_orientation(if stacked {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.rates_row.set_homogeneous(!stacked);
        self.rates_row.set_spacing(if stacked { 8 } else { 16 });
    }

    fn set_unit_mode(&self, use_bits: bool) {
        self.chart.set_scale_kind(if use_bits {
            AxisScaleKind::DecimalBits
        } else {
            AxisScaleKind::BinaryBytes
        });
        self.chart.set_formatter(if use_bits {
            fmt_rate_bits
        } else {
            fmt_rate_bps
        });
        self.chart
            .set_unit_suffix(if use_bits { " b/s" } else { " B/s" });
    }

    fn update(&self, n: &NetSample, use_bits: bool) {
        self.rx_big.set_text(&format_net_rate(n.rx_bps, use_bits));
        self.tx_big.set_text(&format_net_rate(n.tx_bps, use_bits));

        let link = match (n.signal_dbm, n.quality_70, n.speed_mbps) {
            (Some(sig), Some(q), _) => format!("{sig} dBm · quality {q}/70"),
            (Some(sig), None, _) => format!("{sig} dBm"),
            (None, Some(q), _) => format!("quality {q}/70"),
            (None, None, Some(spd)) => format!("{spd} Mbit/s"),
            (None, None, None) => "Connected".into(),
        };
        self.strip_vals[0].set_text(&link);
        self.strip_vals[1].set_text(&fmt_bytes(n.rx_total_bytes));
        self.strip_vals[2].set_text(&fmt_bytes(n.tx_total_bytes));
        if let Some((ref da, ref bars)) = self.signal_indicator {
            let next_bars = wifi_signal_bars(n.signal_dbm, n.quality_70);
            if bars.get() != next_bars {
                bars.set(next_bars);
                if da.is_mapped() {
                    da.queue_draw();
                }
            }
            da.set_tooltip_text(Some(&link));
        }
    }
}

struct NetworkInner {
    ctx: PageContext,
    sub_lbl: gtk4::Label,
    virtual_chk: gtk4::CheckButton,
    bits_btn: gtk4::ToggleButton,
    bytes_btn: gtk4::ToggleButton,
    use_bits: bool,
    agg_panel: gtk4::Box,
    agg_chart: Chart,
    ifaces_flow: gtk4::FlowBox,
    cards: BTreeMap<String, IfaceCard>,
    connected_order: Vec<String>,
    disconn_list: gtk4::ListBox,
    disconn_exp: adw::ExpanderRow,
    disconn_rows: Vec<gtk4::Widget>,
    disconn_sig: Vec<String>,
    bp_level: u8,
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
        let show_virtual = self.virtual_chk.is_active();

        let mut connected: Vec<&NetSample> = Vec::new();
        let mut disconnected: Vec<&NetSample> = Vec::new();
        let mut n_phys = 0usize;
        let mut active_phys = 0usize;
        let mut tot_rx = 0.0_f64;
        let mut tot_tx = 0.0_f64;

        for n in &snap.net {
            if !n.is_virtual {
                n_phys += 1;
                if n.link_up {
                    active_phys += 1;
                }
                tot_rx += n.rx_bps;
                tot_tx += n.tx_bps;
            }
            if !(show_virtual || !n.is_virtual) {
                continue;
            }
            if n.link_up {
                connected.push(n);
            } else {
                disconnected.push(n);
            }
        }

        // Order connected interfaces: physical first, then virtual, then iface name
        connected.sort_by(|a, b| {
            a.is_virtual
                .cmp(&b.is_virtual)
                .then_with(|| a.iface.cmp(&b.iface))
        });
        let want_order: Vec<String> = connected.iter().map(|n| n.iface.clone()).collect();

        // Hide duplicate aggregate chart unless >= 2 active physical NICs carry traffic
        self.agg_panel
            .set_visible(show_aggregate_panel(active_phys));

        if self.connected_order != want_order {
            while let Some(ch) = self.ifaces_flow.first_child() {
                self.ifaces_flow.remove(&ch);
            }
            self.cards.clear();
            for n in &connected {
                let card = IfaceCard::new(n, self.use_bits);
                card.apply_breakpoint(self.bp_level);
                self.ifaces_flow.insert(&card.panel, -1);
                if let Some(child) = card.panel.parent() {
                    child.set_focusable(false);
                }
                self.cards.insert(n.iface.clone(), card);
            }
            self.connected_order = want_order;
        }

        for n in &connected {
            if let Some(card) = self.cards.get(&n.iface) {
                let _ = card.is_virtual;
                card.update(n, self.use_bits);
            }
        }

        // Collapsed disconnected interfaces row
        let dis_sig: Vec<String> = disconnected.iter().map(|n| n.iface.clone()).collect();
        if self.disconn_sig != dis_sig {
            for w in self.disconn_rows.drain(..) {
                self.disconn_exp.remove(&w);
            }
            if disconnected.is_empty() {
                self.disconn_list.set_visible(false);
            } else {
                let names: Vec<&str> = disconnected.iter().map(|n| n.iface.as_str()).collect();
                self.disconn_exp.set_subtitle(&esc(&format!(
                    "{} disconnected · {}",
                    disconnected.len(),
                    names.join(", ")
                )));
                for n in &disconnected {
                    let row = adw::ActionRow::new();
                    row.set_title(&esc(&format!("{} · {}", friendly_iface_title(n), n.iface)));
                    let st_lbl = gtk4::Label::new(Some("Link down"));
                    st_lbl.add_css_class("dim-label");
                    st_lbl.add_css_class("caption");
                    st_lbl.set_valign(gtk4::Align::Center);
                    row.add_suffix(&st_lbl);
                    let w: gtk4::Widget = row.upcast();
                    self.disconn_exp.add_row(&w);
                    self.disconn_rows.push(w);
                }
                self.disconn_list.set_visible(true);
            }
            self.disconn_sig = dis_sig;
        }

        let n_virt = snap.net.len().saturating_sub(n_phys);
        self.sub_lbl.set_text(&format!(
            "{n_phys} physical · {n_virt} virtual · receive {} · send {}",
            format_net_rate(tot_rx, self.use_bits),
            format_net_rate(tot_tx, self.use_bits)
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
        let unit_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        unit_box.add_css_class("linked");
        unit_box.set_valign(gtk4::Align::Center);
        let bytes_btn = gtk4::ToggleButton::with_label("Bytes/s");
        bytes_btn.set_active(true);
        a11y_name(&bytes_btn, "Display throughput in bytes per second");
        let bits_btn = gtk4::ToggleButton::with_label("Bits/s");
        bits_btn.set_group(Some(&bytes_btn));
        a11y_name(&bits_btn, "Display throughput in bits per second");
        unit_box.append(&bytes_btn);
        unit_box.append(&bits_btn);
        pills_box.append(&unit_box);

        let virtual_chk = gtk4::CheckButton::with_label("Show virtual interfaces");
        virtual_chk.add_css_class("tall-check");
        virtual_chk.set_valign(gtk4::Align::Center);
        virtual_chk.set_active(false);
        pills_box.append(&virtual_chk);
        body.append(&header_box);

        let agg_legend = legend_widget(&[
            ("Receive", "primary", Some(&[])),
            ("Send", "gold", Some(&[5.0, 3.0])),
        ]);
        let (agg_panel, _) = monitor_panel(
            "All physical interfaces",
            None,
            Some(agg_legend.upcast_ref()),
        );
        agg_panel.set_visible(false);
        let agg_chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: 0.5,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 65_536.0,
                unit_suffix: " B/s".into(),
                monitor: true,
                scale_kind: AxisScaleKind::BinaryBytes,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Receive", "primary", true, false),
                ChartSeriesSpec::new("Send", "gold", false, false).with_pattern(vec![5.0, 3.0]),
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

        let disconn_list = gtk4::ListBox::new();
        disconn_list.set_selection_mode(gtk4::SelectionMode::None);
        disconn_list.add_css_class("boxed-list");
        disconn_list.set_focusable(false);
        disconn_list.set_visible(false);
        let disconn_exp = adw::ExpanderRow::new();
        disconn_exp.set_title(&esc("Disconnected interfaces"));
        disconn_exp.set_expanded(false);
        disconn_list.append(&disconn_exp);
        body.append(&disconn_list);

        body.append(&monitor_note(
            "Rates come from /proc/net/dev counters. Virtual interfaces (VPN tunnels, bridges, containers) carry traffic that also crosses a physical link, so they are excluded from the physical total.",
        ));

        let inner = Rc::new(RefCell::new(NetworkInner {
            ctx,
            sub_lbl,
            virtual_chk: virtual_chk.clone(),
            bits_btn: bits_btn.clone(),
            bytes_btn: bytes_btn.clone(),
            use_bits: false,
            agg_panel,
            agg_chart,
            ifaces_flow,
            cards: BTreeMap::new(),
            connected_order: Vec::new(),
            disconn_list,
            disconn_exp,
            disconn_rows: Vec::new(),
            disconn_sig: Vec::new(),
            bp_level: 0,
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
        {
            let inner_u = Rc::downgrade(&inner);
            bits_btn.connect_toggled(move |b| {
                let Some(in_rc) = inner_u.upgrade() else {
                    return;
                };
                let use_bits = b.is_active();
                let mut st = in_rc.borrow_mut();
                st.use_bits = use_bits;
                st.agg_chart.set_scale_kind(if use_bits {
                    AxisScaleKind::DecimalBits
                } else {
                    AxisScaleKind::BinaryBytes
                });
                st.agg_chart.set_formatter(if use_bits {
                    fmt_rate_bits
                } else {
                    fmt_rate_bps
                });
                st.agg_chart
                    .set_unit_suffix(if use_bits { " b/s" } else { " B/s" });
                for card in st.cards.values() {
                    card.set_unit_mode(use_bits);
                }
                if let Some(snap) = st.last_snap.clone() {
                    st.apply_snapshot(&snap);
                }
            });
        }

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
        self.pills_box.set_orientation(if level >= 2 {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.pills_box.set_spacing(if level >= 2 { 6 } else { 10 });
        self.pills_box.set_halign(if level >= 2 {
            gtk4::Align::Start
        } else {
            gtk4::Align::End
        });
        let mut st = self.inner.borrow_mut();
        st.bp_level = level;
        st.ifaces_flow
            .set_max_children_per_line(if level >= 2 { 1 } else { 2 });
        for card in st.cards.values() {
            card.apply_breakpoint(level);
        }
    }

    fn save_state(&self) -> Option<serde_json::Value> {
        let st = self.inner.borrow();
        Some(serde_json::json!({
            "show_virtual": st.virtual_chk.is_active(),
            "rate_unit": if st.use_bits { "bits" } else { "bytes" },
        }))
    }

    fn restore_state(&mut self, state: serde_json::Value) {
        let show = state.get("show_virtual").and_then(|v| v.as_bool());
        let bits = state
            .get("rate_unit")
            .and_then(|v| v.as_str())
            .map(|u| u == "bits");
        let (v_chk, b_btn, by_btn) = {
            let st = self.inner.borrow();
            (
                st.virtual_chk.clone(),
                st.bits_btn.clone(),
                st.bytes_btn.clone(),
            )
        };
        if let Some(s) = show {
            v_chk.set_active(s);
        }
        if let Some(use_bits) = bits {
            if use_bits {
                b_btn.set_active(true);
            } else {
                by_btn.set_active(true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_net(iface: &str, kind: &str, wireless: bool, virt: bool) -> NetSample {
        NetSample {
            iface: iface.into(),
            kind: kind.into(),
            is_wireless: wireless,
            is_virtual: virt,
            link_up: true,
            ..NetSample::default()
        }
    }

    #[test]
    fn friendly_titles_and_aggregate_dedup_work() {
        assert_eq!(
            friendly_iface_title(&mk_net("wlan0", "wifi", true, false)),
            "Wi-Fi"
        );
        assert_eq!(
            friendly_iface_title(&mk_net("enp3s0", "ethernet", false, false)),
            "Ethernet"
        );
        assert_eq!(
            friendly_iface_title(&mk_net("wg0", "virtual", false, true)),
            "Virtual"
        );
        assert!(!show_aggregate_panel(0));
        assert!(!show_aggregate_panel(1));
        assert!(show_aggregate_panel(2));
        assert_eq!(format_net_rate(1_250_000.0, true), "10.0 Mbps");
        assert_eq!(format_net_rate(1_048_576.0, false), "1.0 MiB/s");
    }

    #[test]
    fn wifi_signal_bars_buckets_dbm_and_quality() {
        assert_eq!(wifi_signal_bars(Some(-45), None), 4);
        assert_eq!(wifi_signal_bars(Some(-62), None), 3);
        assert_eq!(wifi_signal_bars(Some(-72), None), 2);
        assert_eq!(wifi_signal_bars(Some(-84), None), 1);
        assert_eq!(wifi_signal_bars(None, Some(60)), 4);
        assert_eq!(wifi_signal_bars(None, Some(45)), 3);
        assert_eq!(wifi_signal_bars(None, Some(30)), 2);
        assert_eq!(wifi_signal_bars(None, Some(10)), 1);
        assert_eq!(wifi_signal_bars(None, None), 0);
    }
}
