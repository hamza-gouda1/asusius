// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Memory monitor page at 100% parity with `f532e93:memory.py` + `app_memory.py`:
//! 4 summary stat cards, RAM History with Breakdown/Usage + 1m/2m/5m switcher and
//! synchronized hover/click-pin/keyboard inspect cursor across RAM/PSI/Swap charts,
//! 18-field System memory details grid, collapsible zram/zswap stats,
//! lazy App memory panel with Size/Growth + baseline age, and state save/restore.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use asusius_sys::procs::ProcEntry;
use asusius_sys::sampler::{AppMemoryRow, TelemetrySnapshot};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use serde_json::json;

use crate::chartmath::{AxisScaleKind, SeriesRing};
use crate::charts::{
    classify_psi_pressure, compute_memory_composition, legend_swatch_style, Chart, ChartConfig,
    ChartRefLine, ChartSeriesSpec, MemoryCompositionBar, Meter,
};
use crate::pages::{
    hero_header, monitor_note, monitor_panel, monitor_scroll_page, pill_label, set_pill_tone,
    stat_grid, PageContext,
};
use crate::prefs::load_prefs;
use crate::runtime::SharedTelemetryStore;
use crate::shell::PageWidget;
use crate::viewmodels::{fmt_bytes, fmt_duration, fmt_rate_bps, fmt_temp};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const RING_CADENCE_S: f64 = 0.5;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum BreakdownKey {
    Anon,
    File,
    Shmem,
    Slab,
}

impl BreakdownKey {
    const ALL: [Self; 4] = [Self::Anon, Self::File, Self::Shmem, Self::Slab];

    fn as_str(self) -> &'static str {
        match self {
            Self::Anon => "anon",
            Self::File => "file",
            Self::Shmem => "shmem",
            Self::Slab => "slab",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "anon" => Some(Self::Anon),
            "file" => Some(Self::File),
            "shmem" => Some(Self::Shmem),
            "slab" => Some(Self::Slab),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Anon => "Anonymous",
            Self::File => "File cache",
            Self::Shmem => "Shared / tmpfs",
            Self::Slab => "Kernel slab",
        }
    }

    fn color(self) -> &'static str {
        match self {
            Self::Anon => "primary",
            Self::File => "gold",
            Self::Shmem => "teal",
            Self::Slab => "slate",
        }
    }

    fn pattern(self) -> Option<&'static [f64]> {
        match self {
            Self::Anon => Some(&[]),
            Self::File => Some(&[6.0, 3.0]),
            Self::Shmem => Some(&[2.0, 3.0]),
            Self::Slab => Some(&[8.0, 3.0, 2.0, 3.0]),
        }
    }

    fn spec(self) -> ChartSeriesSpec {
        let mut s = ChartSeriesSpec::new(self.label(), self.color(), false, false);
        if let Some(pat) = self.pattern() {
            s = s.with_pattern(pat.to_vec());
        }
        s
    }

    fn ring(self, store: &SharedTelemetryStore) -> &SeriesRing {
        match self {
            Self::Anon => &store.mem_anon_gib,
            Self::File => &store.mem_file_gib,
            Self::Shmem => &store.mem_shmem_gib,
            Self::Slab => &store.mem_slab_gib,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RamView {
    Breakdown,
    Usage,
}

impl RamView {
    fn as_str(self) -> &'static str {
        match self {
            Self::Breakdown => "breakdown",
            Self::Usage => "usage",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppSortMode {
    Size,
    Growth,
}

impl AppSortMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Size => "size",
            Self::Growth => "growth",
        }
    }
}

fn summary_card(
    caption: &str,
    tip: Option<&str>,
    primary: bool,
) -> (gtk4::Box, gtk4::Label, gtk4::Label) {
    let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 3);
    bx.add_css_class("stat-cell");
    bx.set_valign(gtk4::Align::End);
    let cap = gtk4::Label::new(Some(caption));
    cap.add_css_class("hero-kpi-label");
    cap.set_xalign(0.0);
    cap.set_wrap(true);
    cap.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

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

    let sub = gtk4::Label::new(None);
    sub.add_css_class("stat-sub");
    sub.set_xalign(0.0);
    sub.set_wrap(true);
    sub.set_wrap_mode(gtk4::pango::WrapMode::WordChar);

    bx.append(&cap);
    bx.append(&val);
    bx.append(&sub);
    if let Some(t) = tip {
        bx.set_tooltip_text(Some(t));
    }
    (bx, val, sub)
}

fn set_text_if_changed(lbl: &gtk4::Label, next: &str) {
    if lbl.text() != next {
        lbl.set_text(next);
    }
}

fn readout_row(
    color: &'static str,
    pattern: Option<&'static [f64]>,
    filled: bool,
    name: &str,
) -> (gtk4::Box, gtk4::Label) {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    row.append(&legend_swatch_style(color, pattern, filled));
    let lbl = gtk4::Label::new(Some(name));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    lbl.set_wrap(true);
    lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    row.append(&lbl);
    let val = gtk4::Label::new(Some("–"));
    val.add_css_class("numeric");
    val.add_css_class("stat-cell-value");
    val.set_width_chars(9);
    val.set_xalign(1.0);
    row.append(&val);
    (row, val)
}

fn detail_row(parent: &gtk4::Box, caption: &str, tip: Option<&str>) -> gtk4::Label {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    let lbl = gtk4::Label::new(Some(caption));
    lbl.set_xalign(0.0);
    lbl.set_hexpand(true);
    lbl.set_wrap(true);
    lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    let val = gtk4::Label::new(Some("–"));
    val.add_css_class("numeric");
    val.add_css_class("stat-cell-value");
    val.set_xalign(1.0);
    val.set_wrap(true);
    val.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    row.append(&lbl);
    row.append(&val);
    if let Some(t) = tip {
        row.set_tooltip_text(Some(t));
    }
    parent.append(&row);
    val
}

struct AppRowSlot {
    box_: gtk4::Box,
    img: gtk4::Image,
    name: gtk4::Label,
    meter: Meter,
    size: gtk4::Label,
    growth: gtk4::Label,
    cap: gtk4::Label,
}

impl AppRowSlot {
    fn new() -> Self {
        let box_ = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
        let line = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let img = gtk4::Image::new();
        img.set_pixel_size(16);
        line.append(&img);
        let name = gtk4::Label::new(None);
        name.set_xalign(0.0);
        name.set_hexpand(true);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        line.append(&name);
        let meter = Meter::new(64, 5);
        meter.widget().set_valign(gtk4::Align::Center);
        line.append(meter.widget());
        let size = gtk4::Label::new(None);
        size.add_css_class("numeric");
        size.set_xalign(1.0);
        line.append(&size);
        let growth = gtk4::Label::new(None);
        growth.add_css_class("numeric");
        growth.set_xalign(1.0);
        growth.set_width_chars(9);
        line.append(&growth);
        box_.append(&line);

        let cap = gtk4::Label::new(None);
        cap.add_css_class("section-caption");
        cap.set_xalign(0.0);
        cap.set_wrap(true);
        cap.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        cap.set_visible(false);
        box_.append(&cap);

        Self {
            box_,
            img,
            name,
            meter,
            size,
            growth,
            cap,
        }
    }
}

struct AppPanelWidgets {
    size_btn: gtk4::ToggleButton,
    growth_btn: gtk4::ToggleButton,
    rows_box: gtk4::Box,
    empty_lbl: gtk4::Label,
    note_lbl: gtk4::Label,
    slots: Vec<AppRowSlot>,
}

struct MemPageInner {
    ctx: PageContext,
    temp_unit: String,
    view: RamView,
    range_s: u32,
    pin_ts: Option<f64>,
    hover_ts: Option<f64>,
    sel: HashSet<BreakdownKey>,
    active_breakdown_keys: Vec<BreakdownKey>,
    seg_guard: bool,
    shown: bool,
    app_open: bool,
    app_mode: AppSortMode,
    app_baseline_t: Option<Instant>,
    last_snap: Option<TelemetrySnapshot>,
    last_apps: Vec<AppMemoryRow>,
    summary_cols: i32,
    legend_cols: i32,

    hero_sub: gtk4::Label,
    summary_grid: gtk4::Grid,
    summary_cells: Vec<gtk4::Box>,
    card_in_use: (gtk4::Label, gtk4::Label),
    card_avail: (gtk4::Label, gtk4::Label),
    card_psi: (gtk4::Label, gtk4::Label),
    psi_pill: gtk4::Label,
    card_swap: (gtk4::Label, gtk4::Label),
    comp_bar: MemoryCompositionBar,
    comp_summary: gtk4::Label,
    last_total_bytes: u64,

    duo_box: gtk4::Box,
    ram_controls: gtk4::Box,
    view_btns: HashMap<&'static str, gtk4::ToggleButton>,
    range_btns: HashMap<u32, gtk4::ToggleButton>,
    ram_chart: Chart,
    sample_label: gtk4::Label,
    latest_btn: gtk4::Button,
    legend_box: gtk4::Grid,
    readout_vals: HashMap<BreakdownKey, gtk4::Label>,
    usage_vals: Vec<gtk4::Label>,
    chart_note: gtk4::Label,

    sample_badge: gtk4::Label,
    psi_chart: Chart,
    psi_some_val: gtk4::Label,
    psi_full_val: gtk4::Label,
    psi_note: gtk4::Label,
    swap_chart: Chart,
    swap_in_val: gtk4::Label,
    swap_out_val: gtk4::Label,
    swap_used_val: gtk4::Label,

    comp_toggle: gtk4::ToggleButton,
    comp_reveal: gtk4::Revealer,
    zram_val: gtk4::Label,
    zswap_val: gtk4::Label,

    det_toggle: gtk4::ToggleButton,
    det_reveal: gtk4::Revealer,
    detail_vals: HashMap<&'static str, gtk4::Label>,

    app_toggle: gtk4::ToggleButton,
    app_reveal: gtk4::Revealer,
    app_body: gtk4::Box,
    app_panel: Option<AppPanelWidgets>,
}

pub struct MemoryPage {
    root: gtk4::ScrolledWindow,
    inner: Rc<RefCell<MemPageInner>>,
}

impl MemoryPage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
        let temp_unit = load_prefs().temp_unit;

        let (hdr, _hero_title, hero_sub, _) = hero_header("Memory", "");
        root_box.append(&hdr);

        // 1. 4 summary cards inside a clean tile panel
        let summary_panel = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        summary_panel.add_css_class("tile");
        summary_panel.add_css_class("monitor-panel");
        let summary_grid = gtk4::Grid::new();
        summary_grid.set_column_homogeneous(true);
        summary_grid.set_column_spacing(14);
        summary_grid.set_row_spacing(10);

        let (c_use, u_val, u_sub) =
            summary_card("In use", Some("Total minus available memory"), true);
        let (c_av, a_val, a_sub) = summary_card(
            "Available",
            Some("Usable without swapping (includes reclaimable file cache)"),
            false,
        );
        let (c_psi, p_val, p_sub) = summary_card(
            "Memory pressure",
            Some("Share of time tasks stalled for memory (Linux PSI avg10)"),
            false,
        );
        let psi_pill = pill_label("–", "dim");
        psi_pill.set_halign(gtk4::Align::Start);
        psi_pill.set_margin_top(2);
        c_psi.append(&psi_pill);
        let (c_swp, s_val, s_sub) = summary_card("Swap used", None, false);

        let summary_cells = vec![c_use, c_av, c_psi, c_swp];
        for (i, cell) in summary_cells.iter().enumerate() {
            summary_grid.attach(cell, i as i32, 0, 1, 1);
        }
        summary_panel.append(&summary_grid);
        root_box.append(&summary_panel);

        // 1b. Non-overlapping 6-segment Memory composition bar
        let comp_summary = gtk4::Label::new(Some("–"));
        comp_summary.add_css_class("numeric");
        comp_summary.add_css_class("section-caption");
        comp_summary.set_valign(gtk4::Align::Center);
        let (comp_panel, _) =
            monitor_panel("Memory composition", None, Some(comp_summary.upcast_ref()));
        let comp_bar = MemoryCompositionBar::new(56);
        comp_panel.append(comp_bar.widget());
        root_box.append(&comp_panel);

        // 2. Duo: RAM history + Pressure & swap
        let duo_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
        root_box.append(&duo_box);

        // Left: RAM History panel
        let (ram_panel, _) = monitor_panel("RAM history", None, None);
        let ram_controls = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        ram_controls.set_valign(gtk4::Align::Center);
        ram_controls.set_hexpand(true);

        let view_group = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        view_group.add_css_class("linked");
        let mut view_btns = HashMap::new();
        for (k, lbl) in [("usage", "Usage"), ("breakdown", "Breakdown")] {
            let b = gtk4::ToggleButton::with_label(lbl);
            b.set_active(k == "usage");
            view_group.append(&b);
            view_btns.insert(k, b);
        }
        ram_controls.append(&view_group);

        let ctrl_spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        ctrl_spacer.set_hexpand(true);
        ram_controls.append(&ctrl_spacer);

        let range_group = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        range_group.add_css_class("linked");
        let mut range_btns = HashMap::new();
        for (secs, lbl, tip) in [
            (60u32, "1m", "Last 1 minute"),
            (120, "2m", "Last 2 minutes"),
            (300, "5m", "Last 5 minutes"),
        ] {
            let b = gtk4::ToggleButton::with_label(lbl);
            b.set_active(secs == 120);
            b.set_tooltip_text(Some(tip));
            range_group.append(&b);
            range_btns.insert(secs, b);
        }
        ram_controls.append(&range_group);
        ram_panel.append(&ram_controls);

        let ram_chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: RING_CADENCE_S,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 2.0,
                unit_suffix: " GiB".into(),
                compact: false,
                stacked: false,
                dense_grid: true,
                monitor: true,
                tooltip: false,
                use_max: true,
                scale_kind: AxisScaleKind::BinaryCapacity,
                ..ChartConfig::default()
            },
            BreakdownKey::ALL.iter().map(|k| k.spec()).collect(),
            360,
            235,
        );
        ram_chart.set_formatter(|v| {
            if (v - v.round()).abs() < 0.05 {
                format!("{v:.0} GiB")
            } else {
                format!("{v:.1} GiB")
            }
        });
        ram_chart.widget().set_focusable(true);
        ram_chart.widget().set_focus_on_click(false);
        ram_chart.widget().update_property(&[
            gtk4::accessible::Property::Label("RAM history"),
            gtk4::accessible::Property::Description(
                "RAM history. Use Left and Right to inspect samples, Enter to pin, Escape to return to the latest sample.",
            ),
        ]);
        ram_panel.append(ram_chart.widget());

        let sample_head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let sample_label = gtk4::Label::new(Some("Latest sample"));
        sample_label.add_css_class("heading");
        sample_label.set_xalign(0.0);
        sample_label.set_hexpand(true);
        sample_label.set_wrap(true);
        sample_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        sample_head.append(&sample_label);
        let chart_note =
            monitor_note("Available is the kernel's estimate of RAM usable without swapping.");
        chart_note.set_max_width_chars(38);
        let note_pop = gtk4::Popover::new();
        note_pop.set_child(Some(&chart_note));
        let note_btn = gtk4::MenuButton::builder()
            .icon_name("dialog-information-symbolic")
            .popover(&note_pop)
            .valign(gtk4::Align::Center)
            .build();
        note_btn.add_css_class("flat");
        note_btn.set_tooltip_text(Some("About memory measurements"));
        crate::pages::a11y_name(&note_btn, "About memory measurements");
        sample_head.append(&note_btn);
        let latest_btn = gtk4::Button::with_label("Latest");
        latest_btn.add_css_class("flat");
        latest_btn.set_valign(gtk4::Align::Center);
        latest_btn.set_sensitive(false);
        latest_btn.set_opacity(0.0);
        sample_head.append(&latest_btn);
        ram_panel.append(&sample_head);

        let legend_box = gtk4::Grid::new();
        legend_box.set_column_homogeneous(true);
        legend_box.set_column_spacing(18);
        legend_box.set_row_spacing(6);
        ram_panel.append(&legend_box);
        duo_box.append(&ram_panel);

        // Right: Pressure & swap panel
        let (pres_panel, pres_suffix) = monitor_panel("Pressure & swap", None, None);
        let sample_badge = gtk4::Label::new(Some("Live"));
        sample_badge.add_css_class("pill");
        sample_badge.add_css_class("dim");
        sample_badge.set_width_chars(11);
        sample_badge.set_xalign(0.5);
        sample_badge.set_valign(gtk4::Align::Center);
        pres_suffix.append(&sample_badge);

        let make_block_hdr = |cap: &str, tail: &str| {
            let h = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            let l1 = gtk4::Label::new(Some(cap));
            l1.add_css_class("heading");
            l1.set_xalign(0.0);
            l1.set_hexpand(true);
            l1.set_wrap(true);
            l1.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
            let l2 = gtk4::Label::new(Some(tail));
            l2.add_css_class("caption");
            l2.add_css_class("dim-label");
            l2.set_valign(gtk4::Align::Center);
            h.append(&l1);
            h.append(&l2);
            h
        };

        pres_panel.append(&make_block_hdr("Memory stalls", "10 s average"));
        let psi_chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: RING_CADENCE_S,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 10.0,
                unit_suffix: "%".into(),
                compact: false,
                stacked: false,
                dense_grid: false,
                monitor: true,
                tooltip: false,
                use_max: true,
                scale_kind: AxisScaleKind::Decimal,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("Some", "primary", true, false),
                ChartSeriesSpec::new("Full", "gold", false, false).with_pattern(vec![3.0, 3.0]),
            ],
            240,
            96,
        );
        psi_chart.set_reference_lines(vec![ChartRefLine {
            value: 5.0,
            label: Some("5% warn".into()),
            color: "gold",
            dashed: true,
        }]);
        psi_chart.set_formatter(|v| {
            if (v - v.round()).abs() < 0.05 {
                format!("{v:.0}%")
            } else {
                format!("{v:.1}%")
            }
        });
        pres_panel.append(psi_chart.widget());
        let (r_some, psi_some_val) = readout_row("primary", None, true, "Some tasks");
        let (r_full, psi_full_val) =
            readout_row("gold", Some(&[3.0, 3.0]), false, "All non-idle tasks");
        pres_panel.append(&r_some);
        pres_panel.append(&r_full);
        let psi_note = monitor_note("");
        psi_note.set_visible(false);
        pres_panel.append(&psi_note);

        pres_panel.append(&make_block_hdr("Swap activity", "Amount per second"));
        let swap_chart = Chart::new(
            ChartConfig {
                window_s: 120.0,
                sample_interval_s: RING_CADENCE_S,
                y_fixed: None,
                y_floor: Some(0.0),
                min_span: 65_536.0,
                unit_suffix: String::new(),
                compact: false,
                stacked: false,
                dense_grid: false,
                monitor: true,
                tooltip: false,
                use_max: true,
                scale_kind: AxisScaleKind::BinaryBytes,
                ..ChartConfig::default()
            },
            vec![
                ChartSeriesSpec::new("In", "teal", true, false),
                ChartSeriesSpec::new("Out", "gold", false, false).with_pattern(vec![4.0, 3.0]),
            ],
            240,
            96,
        );
        swap_chart.set_formatter(fmt_rate_bps);
        pres_panel.append(swap_chart.widget());
        let (r_in, swap_in_val) = readout_row("teal", None, true, "Swap in");
        let (r_out, swap_out_val) = readout_row("gold", Some(&[4.0, 3.0]), false, "Swap out");
        pres_panel.append(&r_in);
        pres_panel.append(&r_out);
        let swap_used_val = detail_row(
            &pres_panel,
            "Swap used",
            Some("Measured at the selected sample; the summary card shows the latest reading."),
        );

        let comp_head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let comp_lbl = gtk4::Label::new(Some("Compressed memory"));
        comp_lbl.add_css_class("heading");
        comp_lbl.set_xalign(0.0);
        comp_lbl.set_hexpand(true);
        comp_lbl.set_wrap(true);
        comp_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        comp_head.append(&comp_lbl);
        let comp_toggle = gtk4::ToggleButton::with_label("Show");
        comp_toggle.set_valign(gtk4::Align::Center);
        comp_head.append(&comp_toggle);
        pres_panel.append(&comp_head);

        let comp_body = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        let zram_val = detail_row(
            &comp_body,
            "On zram",
            Some("Compressed RAM block devices and their memory allocation."),
        );
        let zswap_val = detail_row(
            &comp_body,
            "zswap",
            Some("Compressed cache of swapped pages in RAM"),
        );
        let comp_reveal = gtk4::Revealer::new();
        comp_reveal.set_transition_type(gtk4::RevealerTransitionType::SlideDown);
        comp_reveal.set_reveal_child(false);
        comp_reveal.set_child(Some(&comp_body));
        pres_panel.append(&comp_reveal);
        duo_box.append(&pres_panel);

        // 3. Lazy App memory panel
        let (app_panel_box, app_suffix) = monitor_panel("App memory", None, None);
        let app_toggle = gtk4::ToggleButton::with_label("Show");
        app_toggle.set_valign(gtk4::Align::Center);
        app_suffix.append(&app_toggle);
        let app_body = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        app_body.append(&monitor_note(
            "Private RAM estimates for recognized apps. Growth is measured from when this panel opened.",
        ));
        let app_reveal = gtk4::Revealer::new();
        app_reveal.set_transition_type(gtk4::RevealerTransitionType::SlideDown);
        app_reveal.set_reveal_child(false);
        app_reveal.set_child(Some(&app_body));
        app_panel_box.append(&app_reveal);
        root_box.append(&app_panel_box);

        // 4. 18-field System memory details panel organized into 4 logical groups
        let (det_panel, det_suffix) = monitor_panel("System memory details", None, None);
        let det_toggle = gtk4::ToggleButton::with_label("Show");
        det_toggle.set_valign(gtk4::Align::Center);
        det_suffix.append(&det_toggle);
        let det_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        let mut detail_vals: HashMap<&'static str, gtk4::Label> = HashMap::new();
        let groups: [(&str, &[(&'static str, &'static str)]); 4] = [
            (
                "Processes",
                &[
                    ("total", "Total"),
                    ("available", "Available"),
                    ("anon", "Active / Inactive Anon"),
                    ("shmem", "Shared (tmpfs, shm)"),
                ],
            ),
            (
                "File cache",
                &[
                    ("file", "Active / Inactive File"),
                    ("buffers", "Buffers"),
                    ("cached", "Cached"),
                    ("dirty", "Dirty"),
                    ("writeback", "Writeback"),
                ],
            ),
            (
                "Kernel",
                &[
                    ("slab", "Slab"),
                    ("sreclaim", "Slab reclaimable"),
                    ("sunreclaim", "Slab unreclaimable"),
                    ("pagetables", "Page tables"),
                    ("kstack", "Kernel stacks"),
                ],
            ),
            (
                "Swap & VM",
                &[
                    ("swap_cached", "Swap cached"),
                    ("committed", "Committed VM"),
                    ("dimm_temp", "Module temperature"),
                    ("psi", "PSI (some / full)"),
                ],
            ),
        ];
        for (title, items) in groups {
            let g_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            let g_cap = gtk4::Label::new(Some(title));
            g_cap.add_css_class("section-caption");
            g_cap.set_xalign(0.0);
            g_box.append(&g_cap);
            let pairs: Vec<(&str, &str)> = items.iter().map(|&(_, label)| (label, "–")).collect();
            let (fb, vals) = stat_grid(&pairs, 2, 4);
            for ((key, _), lbl) in items.iter().zip(vals) {
                detail_vals.insert(*key, lbl);
            }
            g_box.append(&fb);
            det_box.append(&g_box);
        }
        let det_reveal = gtk4::Revealer::new();
        det_reveal.set_transition_type(gtk4::RevealerTransitionType::SlideDown);
        det_reveal.set_reveal_child(false);
        det_reveal.set_child(Some(&det_box));
        det_panel.append(&det_reveal);
        root_box.append(&det_panel);

        let sel_set: HashSet<BreakdownKey> = BreakdownKey::ALL.iter().copied().collect();

        let inner = Rc::new(RefCell::new(MemPageInner {
            ctx,
            temp_unit,
            view: RamView::Usage,
            range_s: 120,
            pin_ts: None,
            hover_ts: None,
            sel: sel_set,
            active_breakdown_keys: BreakdownKey::ALL.to_vec(),
            seg_guard: false,
            shown: false,
            app_open: false,
            app_mode: AppSortMode::Size,
            app_baseline_t: None,
            last_snap: None,
            last_apps: Vec::new(),
            summary_cols: 4,
            legend_cols: 2,
            hero_sub,
            summary_grid,
            summary_cells,
            card_in_use: (u_val, u_sub),
            card_avail: (a_val, a_sub),
            card_psi: (p_val, p_sub),
            psi_pill,
            card_swap: (s_val, s_sub),
            comp_bar,
            comp_summary,
            last_total_bytes: 0,
            duo_box,
            ram_controls,
            view_btns: view_btns.clone(),
            range_btns: range_btns.clone(),
            ram_chart: ram_chart.clone(),
            sample_label,
            latest_btn: latest_btn.clone(),
            legend_box,
            readout_vals: HashMap::new(),
            usage_vals: Vec::new(),
            chart_note,
            sample_badge,
            psi_chart: psi_chart.clone(),
            psi_some_val,
            psi_full_val,
            psi_note,
            swap_chart: swap_chart.clone(),
            swap_in_val,
            swap_out_val,
            swap_used_val,
            comp_toggle: comp_toggle.clone(),
            comp_reveal: comp_reveal.clone(),
            zram_val,
            zswap_val,
            det_toggle: det_toggle.clone(),
            det_reveal: det_reveal.clone(),
            detail_vals,
            app_toggle: app_toggle.clone(),
            app_reveal: app_reveal.clone(),
            app_body,
            app_panel: None,
        }));

        // Wire view & range toggles
        for (k, b) in view_btns {
            let w = Rc::downgrade(&inner);
            let target = if k == "usage" {
                RamView::Usage
            } else {
                RamView::Breakdown
            };
            b.connect_toggled(move |btn| {
                if let Some(rc) = w.upgrade() {
                    on_view_toggled(&rc, btn, target);
                }
            });
        }
        for (secs, b) in range_btns {
            let w = Rc::downgrade(&inner);
            b.connect_toggled(move |btn| {
                if let Some(rc) = w.upgrade() {
                    on_range_toggled(&rc, btn, secs);
                }
            });
        }

        // Wire disclosures
        {
            let w = Rc::downgrade(&inner);
            comp_toggle.connect_toggled(move |b| {
                if let Some(rc) = w.upgrade() {
                    let st = rc.borrow();
                    let active = b.is_active();
                    st.comp_reveal.set_reveal_child(active);
                    b.set_label(if active { "Hide" } else { "Show" });
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            det_toggle.connect_toggled(move |b| {
                if let Some(rc) = w.upgrade() {
                    let st = rc.borrow();
                    let active = b.is_active();
                    st.det_reveal.set_reveal_child(active);
                    b.set_label(if active { "Hide" } else { "Show" });
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            app_toggle.connect_toggled(move |b| {
                if let Some(rc) = w.upgrade() {
                    set_app_panel_open(&rc, b.is_active());
                }
            });
        }

        // Wire Latest button & inspect cursor controllers on ram_chart
        {
            let w = Rc::downgrade(&inner);
            latest_btn.connect_clicked(move |_| {
                if let Some(rc) = w.upgrade() {
                    {
                        let mut st = rc.borrow_mut();
                        st.pin_ts = None;
                        st.hover_ts = None;
                    }
                    refresh_readout(&rc);
                }
            });
        }
        // Bidirectional zero-lag linked hover across all 3 charts (uses Chart's VSync tick cache)
        for chart in [&ram_chart, &psi_chart, &swap_chart] {
            let w_h = Rc::downgrade(&inner);
            chart.set_on_hover_ts(move |ts| {
                let Some(rc) = w_h.upgrade() else {
                    return;
                };
                let changed = {
                    let mut st = rc.borrow_mut();
                    let active = ts.is_some();
                    st.ram_chart.set_hover_cache_hint(active);
                    st.psi_chart.set_hover_cache_hint(active);
                    st.swap_chart.set_hover_cache_hint(active);
                    if st.pin_ts.is_some() {
                        false
                    } else if ts != st.hover_ts {
                        st.hover_ts = ts;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    refresh_readout(&rc);
                }
            });
        }
        {
            let click = gtk4::GestureClick::new();
            let w = Rc::downgrade(&inner);
            click.connect_released(move |_, _, x, _| {
                let Some(rc) = w.upgrade() else {
                    return;
                };
                let target = {
                    let st = rc.borrow();
                    st.ram_chart
                        .ts_at_x(x)
                        .and_then(|t| nearest_sample_ts(&st, t))
                };
                if let Some(t) = target {
                    {
                        let mut st = rc.borrow_mut();
                        st.hover_ts = None;
                        st.pin_ts = Some(t);
                    }
                    refresh_readout(&rc);
                }
            });
            ram_chart.widget().add_controller(click);
        }
        {
            let keys = gtk4::EventControllerKey::new();
            let w = Rc::downgrade(&inner);
            keys.connect_key_pressed(move |_, key, _, _| {
                let Some(rc) = w.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if key == gdk::Key::Escape {
                    let had = {
                        let mut st = rc.borrow_mut();
                        let h = st.pin_ts.is_some() || st.hover_ts.is_some();
                        st.pin_ts = None;
                        st.hover_ts = None;
                        h
                    };
                    if had {
                        refresh_readout(&rc);
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }
                if key == gdk::Key::Return || key == gdk::Key::KP_Enter {
                    let cur = {
                        let mut st = rc.borrow_mut();
                        let c = selected_ts(&mut st);
                        if let Some(t) = c {
                            st.pin_ts = Some(t);
                            st.hover_ts = None;
                        }
                        c.is_some()
                    };
                    if cur {
                        refresh_readout(&rc);
                    }
                    return glib::Propagation::Stop;
                }
                if key == gdk::Key::Left || key == gdk::Key::Right {
                    let delta = if key == gdk::Key::Left { -1 } else { 1 };
                    let moved = {
                        let mut st = rc.borrow_mut();
                        if let Some(cur) = selected_ts(&mut st) {
                            if let Some(nxt) = step_sample_ts(&st, cur, delta) {
                                if st.pin_ts.is_some() {
                                    st.pin_ts = Some(nxt);
                                } else {
                                    st.hover_ts = Some(nxt);
                                }
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if moved {
                        refresh_readout(&rc);
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            ram_chart.widget().add_controller(keys);
        }

        apply_ram_view(&inner);

        Self {
            root: monitor_scroll_page(&root_box),
            inner,
        }
    }
}

fn sync_charts(rc: &Rc<RefCell<MemPageInner>>) {
    let st = rc.borrow();
    let arc = st.ctx.hub.telemetry_store();
    let Ok(store) = arc.lock() else {
        return;
    };
    if st.view == RamView::Usage {
        st.ram_chart
            .sync_from_rings(&[&store.mem_used_gib, &store.mem_reclaim_cache_gib]);
    } else {
        let rings: Vec<&SeriesRing> = st
            .active_breakdown_keys
            .iter()
            .map(|k| k.ring(&store))
            .collect();
        st.ram_chart.sync_from_rings(&rings);
    }
    st.psi_chart
        .sync_from_rings(&[&store.mem_psi_some, &store.mem_psi_full]);
    st.swap_chart
        .sync_from_rings(&[&store.mem_swap_in_bps, &store.mem_swap_out_bps]);
}

fn nearest_sample_ts(st: &MemPageInner, ts: f64) -> Option<f64> {
    let arc = st.ctx.hub.telemetry_store();
    let store = arc.lock().ok()?;
    store
        .mem_used_gib
        .nearest_sample(ts, RING_CADENCE_S * 1.6)
        .map(|(t, _)| t)
}

fn step_sample_ts(st: &MemPageInner, cur: f64, delta: isize) -> Option<f64> {
    let arc = st.ctx.hub.telemetry_store();
    let store = arc.lock().ok()?;
    let (latest, _) = store.mem_used_gib.latest()?;
    let earliest = latest - f64::from(st.range_s);
    store.mem_used_gib.step_sample_ts(cur, earliest, delta)
}

fn selected_ts(st: &mut MemPageInner) -> Option<f64> {
    let arc = st.ctx.hub.telemetry_store();
    let Ok(store) = arc.lock() else {
        return None;
    };
    let (last, _) = store.mem_used_gib.latest()?;
    let range_s = f64::from(st.range_s);
    let earliest = (last - range_s).max(
        store
            .mem_used_gib
            .first_finite_since(last - range_s)
            .unwrap_or(last),
    );
    if let Some(pt) = st.pin_ts {
        if earliest <= pt && pt <= last {
            return Some(pt);
        }
        st.pin_ts = None;
    }
    if let Some(ht) = st.hover_ts {
        if earliest <= ht && ht <= last {
            return Some(ht);
        }
        st.hover_ts = None;
    }
    Some(last)
}

fn on_view_toggled(rc: &Rc<RefCell<MemPageInner>>, btn: &gtk4::ToggleButton, view: RamView) {
    let already_guarded = rc.borrow().seg_guard;
    if already_guarded {
        return;
    }
    if !btn.is_active() {
        rc.borrow_mut().seg_guard = true;
        btn.set_active(true);
        rc.borrow_mut().seg_guard = false;
        return;
    }
    let (btns, changed) = {
        let mut st = rc.borrow_mut();
        st.seg_guard = true;
        let changed = st.view != view;
        st.view = view;
        (st.view_btns.clone(), changed)
    };
    for (k, b) in btns {
        b.set_active((k == "usage") == (view == RamView::Usage));
    }
    rc.borrow_mut().seg_guard = false;
    if changed {
        apply_ram_view(rc);
    }
}

fn apply_ram_view(rc: &Rc<RefCell<MemPageInner>>) {
    {
        let mut st = rc.borrow_mut();
        let usage = st.view == RamView::Usage;
        if usage {
            let s1 = ChartSeriesSpec::new("In use", "primary", true, false);
            let s2 = ChartSeriesSpec::new("Reclaimable cache", "gold", false, false)
                .with_pattern(vec![5.0, 3.0]);
            st.ram_chart.set_series(vec![s1, s2], false);
            let total_gib = st
                .last_snap
                .as_ref()
                .map(|s| (s.mem.total_bytes as f64) / GIB)
                .filter(|&g| g > 0.0);
            st.ram_chart.set_y_fixed(total_gib.map(|g| (0.0, g)));
            st.ram_chart.set_reference_lines(
                total_gib
                    .map(|g| {
                        vec![ChartRefLine {
                            value: g,
                            label: Some(format!("{g:.1} GiB total")),
                            color: "muted",
                            dashed: true,
                        }]
                    })
                    .unwrap_or_default(),
            );
            st.chart_note
                .set_text("In use is MemTotal minus MemAvailable. Open space above the line is RAM usable immediately without swapping.");
        } else {
            let active_keys: Vec<BreakdownKey> = BreakdownKey::ALL
                .iter()
                .copied()
                .filter(|k| st.sel.contains(k))
                .collect();
            let specs: Vec<ChartSeriesSpec> = active_keys.iter().map(|k| k.spec()).collect();
            st.active_breakdown_keys = active_keys;
            st.ram_chart.set_series(specs, false);
            let total_gib = st
                .last_snap
                .as_ref()
                .map(|s| (s.mem.total_bytes as f64) / GIB)
                .filter(|&g| g > 0.0);
            st.ram_chart.set_y_fixed(total_gib.map(|g| (0.0, g)));
            st.ram_chart.set_reference_lines(Vec::new());
            st.chart_note.set_text(
                "File cache covers the file-backed LRU. These kernel counters can overlap.",
            );
        }
    }
    sync_charts(rc);
    rebuild_legend(rc);
    refresh_readout(rc);
}

fn on_range_toggled(rc: &Rc<RefCell<MemPageInner>>, btn: &gtk4::ToggleButton, secs: u32) {
    if rc.borrow().seg_guard {
        return;
    }
    if !btn.is_active() {
        rc.borrow_mut().seg_guard = true;
        btn.set_active(true);
        rc.borrow_mut().seg_guard = false;
        return;
    }
    let btns = {
        let mut st = rc.borrow_mut();
        st.seg_guard = true;
        st.range_s = secs;
        st.pin_ts = None;
        st.hover_ts = None;
        st.ram_chart.set_window_s(f64::from(secs));
        st.psi_chart.set_window_s(f64::from(secs));
        st.swap_chart.set_window_s(f64::from(secs));
        st.range_btns.clone()
    };
    for (s, b) in btns {
        b.set_active(s == secs);
    }
    rc.borrow_mut().seg_guard = false;
    refresh_readout(rc);
}

fn on_legend_toggled(rc: &Rc<RefCell<MemPageInner>>, btn: &gtk4::ToggleButton, key: BreakdownKey) {
    if rc.borrow().seg_guard {
        return;
    }
    let on = btn.is_active();
    {
        let mut st = rc.borrow_mut();
        if !on && st.sel.contains(&key) && st.sel.len() == 1 {
            st.seg_guard = true;
            drop(st);
            btn.set_active(true);
            rc.borrow_mut().seg_guard = false;
            return;
        }
        if on {
            st.sel.insert(key);
        } else {
            st.sel.remove(&key);
        }
        let active_keys: Vec<BreakdownKey> = BreakdownKey::ALL
            .iter()
            .copied()
            .filter(|k| st.sel.contains(k))
            .collect();
        let specs: Vec<ChartSeriesSpec> = active_keys.iter().map(|k| k.spec()).collect();
        st.active_breakdown_keys = active_keys;
        st.ram_chart.set_series(specs, false);
    }
    sync_charts(rc);
    refresh_readout(rc);
}

fn rebuild_legend(rc: &Rc<RefCell<MemPageInner>>) {
    let (legend_box, view, sel, legend_cols) = {
        let mut st = rc.borrow_mut();
        st.seg_guard = true;
        st.readout_vals.clear();
        st.usage_vals.clear();
        (
            st.legend_box.clone(),
            st.view,
            st.sel.clone(),
            st.legend_cols.max(1),
        )
    };

    while let Some(c) = legend_box.first_child() {
        legend_box.remove(&c);
    }

    if view == RamView::Breakdown {
        let mut new_readout = HashMap::new();
        for (i, &key) in BreakdownKey::ALL.iter().enumerate() {
            let (row, val) = readout_row(key.color(), key.pattern(), false, key.label());
            new_readout.insert(key, val);
            let btn = gtk4::ToggleButton::new();
            btn.add_css_class("legend-row");
            btn.add_css_class("flat");
            btn.set_tooltip_text(Some("Click to show or hide this trace"));
            btn.set_active(sel.contains(&key));
            btn.set_child(Some(&row));
            let w = Rc::downgrade(rc);
            btn.connect_toggled(move |b| {
                if let Some(inner) = w.upgrade() {
                    on_legend_toggled(&inner, b, key);
                }
            });
            legend_box.attach(
                &btn,
                (i as i32) % legend_cols,
                (i as i32) / legend_cols,
                1,
                1,
            );
        }
        rc.borrow_mut().readout_vals = new_readout;
    } else {
        let mut uvals = Vec::new();
        for (i, (name, col, pat, filled)) in [
            ("In use", "primary", None, true),
            ("Reclaimable cache", "gold", Some(&[5.0, 3.0][..]), false),
            ("Available", "muted", None, false),
        ]
        .into_iter()
        .enumerate()
        {
            let (row, val) = readout_row(col, pat, filled, name);
            uvals.push(val);
            legend_box.attach(
                &row,
                (i as i32) % legend_cols,
                (i as i32) / legend_cols,
                1,
                1,
            );
        }
        rc.borrow_mut().usage_vals = uvals;
    }
    rc.borrow_mut().seg_guard = false;
}

fn fmt_gib_as_bytes(gib: Option<f64>) -> String {
    match gib {
        Some(v) if v.is_finite() && v >= 0.0 => fmt_bytes((v * GIB).round() as u64),
        _ => "–".into(),
    }
}

fn refresh_readout(rc: &Rc<RefCell<MemPageInner>>) {
    let mut st = rc.borrow_mut();
    let pinned = st.pin_ts.is_some();
    let active_inspect = st.pin_ts.is_some() || st.hover_ts.is_some();
    let sel_ts = if active_inspect {
        selected_ts(&mut st)
    } else {
        st.ram_chart.latest_ts()
    };
    let last_ts = st.ram_chart.latest_ts();
    let at_latest = !active_inspect
        || sel_ts.is_none()
        || last_ts.is_none()
        || (last_ts.unwrap_or(0.0) - sel_ts.unwrap_or(0.0)) <= 0.25;

    let sample_txt = match (pinned, at_latest, sel_ts, last_ts) {
        (true, true, _, _) => "Pinned · latest".to_string(),
        (true, false, Some(s), Some(l)) => {
            format!("Pinned · {} ago", fmt_duration((l - s).max(0.0)))
        }
        (false, true, _, _) => "Latest sample".to_string(),
        (false, false, Some(s), Some(l)) => {
            format!("{} ago", fmt_duration((l - s).max(0.0)))
        }
        _ => "Latest sample".to_string(),
    };
    set_text_if_changed(&st.sample_label, &sample_txt);
    st.latest_btn.set_sensitive(pinned);
    st.latest_btn.set_opacity(if pinned { 1.0 } else { 0.0 });

    let (badge_txt, badge_tone) = match (pinned, at_latest, sel_ts, last_ts) {
        (true, false, Some(s), Some(l)) => (
            format!("Pin · -{}", fmt_duration((l - s).max(0.0))),
            "accent",
        ),
        (true, true, _, _) => ("Pinned".to_string(), "accent"),
        (false, false, Some(s), Some(l)) => {
            (format!("-{}", fmt_duration((l - s).max(0.0))), "accent")
        }
        _ => ("Live".to_string(), "dim"),
    };
    if st.sample_badge.text() != badge_txt {
        set_pill_tone(&st.sample_badge, &badge_txt, badge_tone);
    }

    let total_gib = st
        .last_snap
        .as_ref()
        .map(|s| (s.mem.total_bytes as f64) / GIB)
        .filter(|&g| g > 0.0);

    if st.view == RamView::Usage {
        if let Some(ts) = sel_ts {
            let used_g = st.ram_chart.value_at(0, ts);
            let cache_g = st.ram_chart.value_at(1, ts);
            let avail_g = match (total_gib, used_g) {
                (Some(tot), Some(u)) => Some((tot - u).max(0.0)),
                _ => None,
            };
            if let Some(l) = st.usage_vals.first() {
                set_text_if_changed(l, &fmt_gib_as_bytes(used_g));
            }
            if let Some(l) = st.usage_vals.get(1) {
                set_text_if_changed(l, &fmt_gib_as_bytes(cache_g));
            }
            if let Some(l) = st.usage_vals.get(2) {
                set_text_if_changed(l, &fmt_gib_as_bytes(avail_g));
            }
        } else {
            for l in &st.usage_vals {
                set_text_if_changed(l, "–");
            }
        }
    } else {
        for (&key, lbl) in &st.readout_vals {
            let idx = st.active_breakdown_keys.iter().position(|&k| k == key);
            let val_s = match (idx, sel_ts) {
                (Some(i), Some(ts)) => fmt_gib_as_bytes(st.ram_chart.value_at(i, ts)),
                (None, Some(ts)) => {
                    let arc = st.ctx.hub.telemetry_store();
                    let found = arc.lock().ok().and_then(|store| {
                        key.ring(&store)
                            .nearest_finite_value(ts, RING_CADENCE_S * 1.6)
                    });
                    fmt_gib_as_bytes(found)
                }
                _ => "–".into(),
            };
            set_text_if_changed(lbl, &val_s);
        }
    }

    let (some_v, full_v, in_v, out_v) = match sel_ts {
        Some(ts) => (
            st.psi_chart.value_at(0, ts),
            st.psi_chart.value_at(1, ts),
            st.swap_chart.value_at(0, ts),
            st.swap_chart.value_at(1, ts),
        ),
        None => (None, None, None, None),
    };
    set_text_if_changed(
        &st.psi_some_val,
        &some_v
            .map(|v| format!("{v:.2}%"))
            .unwrap_or_else(|| "–".into()),
    );
    set_text_if_changed(
        &st.psi_full_val,
        &full_v
            .map(|v| format!("{v:.2}%"))
            .unwrap_or_else(|| "–".into()),
    );
    set_text_if_changed(
        &st.swap_in_val,
        &in_v.map(fmt_rate_bps).unwrap_or_else(|| "–".into()),
    );
    set_text_if_changed(
        &st.swap_out_val,
        &out_v.map(fmt_rate_bps).unwrap_or_else(|| "–".into()),
    );

    let swap_txt = match st.last_snap.as_ref() {
        Some(snap) if snap.mem.swap_total_bytes == 0 => "No swap configured".into(),
        Some(snap) => {
            if let Some(ts) = active_inspect.then_some(sel_ts).flatten() {
                let arc = st.ctx.hub.telemetry_store();
                let hist = arc.lock().ok().and_then(|store| {
                    store
                        .mem_swap_used_gib
                        .nearest_finite_value(ts, RING_CADENCE_S * 1.6)
                });
                match hist {
                    Some(g) => fmt_gib_as_bytes(Some(g)),
                    None => fmt_bytes(snap.mem.swap_used_bytes),
                }
            } else {
                fmt_bytes(snap.mem.swap_used_bytes)
            }
        }
        None => "–".into(),
    };
    set_text_if_changed(&st.swap_used_val, &swap_txt);

    let cursor_ts = active_inspect.then_some(sel_ts).flatten();
    st.ram_chart.set_cursor_ts(cursor_ts);
    st.psi_chart.set_cursor_ts(cursor_ts);
    st.swap_chart.set_cursor_ts(cursor_ts);
}

fn ensure_app_panel_built(rc: &Rc<RefCell<MemPageInner>>) {
    let mut st = rc.borrow_mut();
    if st.app_panel.is_some() {
        return;
    }
    let head = gtk4::FlowBox::new();
    head.set_selection_mode(gtk4::SelectionMode::None);
    head.set_homogeneous(false);
    head.set_max_children_per_line(3);
    head.set_column_spacing(8);
    head.set_row_spacing(6);
    head.set_hexpand(true);

    let size_btn = gtk4::ToggleButton::with_label("Size");
    size_btn.set_active(st.app_mode == AppSortMode::Size);
    let growth_btn = gtk4::ToggleButton::with_label("Growth");
    growth_btn.set_group(Some(&size_btn));
    growth_btn.set_active(st.app_mode == AppSortMode::Growth);
    let open_btn = gtk4::Button::with_label("Open Processes");
    open_btn.set_tooltip_text(Some("Open the Processes page"));
    open_btn.set_halign(gtk4::Align::End);

    for (w, expand) in [
        (size_btn.upcast_ref::<gtk4::Widget>(), false),
        (growth_btn.upcast_ref::<gtk4::Widget>(), false),
        (open_btn.upcast_ref::<gtk4::Widget>(), true),
    ] {
        head.insert(w, -1);
        if let Some(child) = w.parent() {
            child.set_focusable(false);
            if expand {
                child.set_hexpand(true);
            }
        }
    }
    st.app_body.append(&head);

    let rows_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    let empty_lbl = gtk4::Label::new(Some("Reading processes…"));
    empty_lbl.add_css_class("section-caption");
    empty_lbl.set_xalign(0.0);
    rows_box.append(&empty_lbl);
    st.app_body.append(&rows_box);

    let note_lbl = monitor_note("");
    note_lbl.set_visible(false);
    st.app_body.append(&note_lbl);

    let mut slots = Vec::with_capacity(5);
    for _ in 0..5 {
        slots.push(AppRowSlot::new());
    }

    let w_sz = Rc::downgrade(rc);
    size_btn.connect_toggled(move |b| {
        if b.is_active() {
            if let Some(inner) = w_sz.upgrade() {
                inner.borrow_mut().app_mode = AppSortMode::Size;
                refresh_app_panel(&inner);
            }
        }
    });
    let w_gr = Rc::downgrade(rc);
    growth_btn.connect_toggled(move |b| {
        if b.is_active() {
            if let Some(inner) = w_gr.upgrade() {
                inner.borrow_mut().app_mode = AppSortMode::Growth;
                refresh_app_panel(&inner);
            }
        }
    });
    let nav = Rc::clone(&st.ctx.navigate);
    open_btn.connect_clicked(move |_| nav("processes"));

    st.app_panel = Some(AppPanelWidgets {
        size_btn,
        growth_btn,
        rows_box,
        empty_lbl,
        note_lbl,
        slots,
    });
}

fn set_app_panel_open(rc: &Rc<RefCell<MemPageInner>>, open: bool) {
    if open {
        ensure_app_panel_built(rc);
    }
    {
        let mut st = rc.borrow_mut();
        st.app_open = open;
        st.app_reveal.set_reveal_child(open);
        st.app_toggle.set_label(if open { "Hide" } else { "Show" });
        st.ctx
            .hub
            .want_processes
            .store(open && st.shown, Ordering::Relaxed);
        if !open {
            st.app_baseline_t = None;
            st.last_apps.clear();
        }
    }
    refresh_app_panel(rc);
}

fn refresh_app_panel(rc: &Rc<RefCell<MemPageInner>>) {
    let mut st = rc.borrow_mut();
    let app_open = st.app_open;
    let app_mode = st.app_mode;
    let baseline_age = st.app_baseline_t.map(|t| t.elapsed().as_secs_f64());
    let apps = st.last_apps.clone();
    let last_total_bytes = st.last_total_bytes;
    let resolver = Rc::clone(&st.ctx.app_resolver);

    let Some(ref mut panel) = st.app_panel else {
        return;
    };

    let mut ranked: Vec<(AppMemoryRow, String, Option<gtk4::gio::Icon>)> = Vec::new();
    for row in &apps {
        if let Some(res) = resolver.resolve_app(&row.app_id, None, None, row.launched) {
            ranked.push((row.clone(), res.display_name, res.icon));
        }
    }
    match app_mode {
        AppSortMode::Size => ranked.sort_by_key(|(r, _, _)| std::cmp::Reverse(r.size_bytes)),
        AppSortMode::Growth => ranked.sort_by(|(a, _, _), (b, _, _)| {
            b.growth_bytes
                .unwrap_or(i64::MIN)
                .cmp(&a.growth_bytes.unwrap_or(i64::MIN))
                .then_with(|| b.size_bytes.cmp(&a.size_bytes))
        }),
    }
    ranked.truncate(5);

    while let Some(c) = panel.rows_box.first_child() {
        panel.rows_box.remove(&c);
    }

    if ranked.is_empty() {
        panel.empty_lbl.set_text(if app_open {
            "Reading processes…"
        } else {
            "–"
        });
        panel.rows_box.append(&panel.empty_lbl);
        panel.note_lbl.set_visible(false);
        return;
    }

    let denom = (last_total_bytes as f64)
        .max(ranked[0].0.size_bytes as f64)
        .max(1.0);
    for (idx, (row, name, icon)) in ranked.iter().enumerate() {
        let slot = &panel.slots[idx];
        let share = (row.size_bytes as f64 / denom).clamp(0.0, 1.0);
        slot.meter.set_fraction(share, share >= 0.25);
        if let Some(ref ico) = icon {
            let already_same = slot
                .img
                .gicon()
                .as_ref()
                .is_some_and(|cur| cur.equal(Some(ico)));
            if !already_same {
                slot.img.set_from_gicon(ico);
            }
            slot.img.set_visible(true);
        } else {
            slot.img.set_visible(false);
        }
        let title = if row.proc_count > 1 {
            format!("{name}  ({})", row.proc_count)
        } else {
            name.clone()
        };
        slot.name.set_text(&title);
        slot.name.set_tooltip_text(Some(&title));

        let approx = row.size_bytes == 0;
        let size_txt = if approx {
            format!("{}  ≈", fmt_bytes(row.size_bytes))
        } else {
            fmt_bytes(row.size_bytes)
        };
        slot.size.set_text(&size_txt);
        slot.size.set_tooltip_text(Some(if approx {
            "Approximate private memory; ≈: fallback estimate"
        } else {
            "Approximate private memory (statm resident - shared)"
        }));

        let growth_txt = if let Some(g) = row.growth_bytes {
            if g >= 0 {
                format!("+{}", fmt_bytes(g as u64))
            } else {
                format!("-{}", fmt_bytes((-g) as u64))
            }
        } else if row.is_new {
            "New".to_string()
        } else {
            "–".to_string()
        };
        slot.growth.set_text(&growth_txt);

        if app_mode == AppSortMode::Growth {
            if let Some(age) = baseline_age {
                slot.cap
                    .set_text(&format!("baseline {} ago", fmt_duration(age)));
                slot.cap.set_visible(true);
            } else {
                slot.cap.set_visible(false);
            }
        } else {
            slot.cap.set_visible(false);
        }
        panel.rows_box.append(&slot.box_);
    }

    if app_open && app_mode == AppSortMode::Growth {
        panel
            .note_lbl
            .set_text("Growth is the change since the first valid sample after opening");
        panel.note_lbl.set_visible(true);
    } else {
        panel.note_lbl.set_visible(false);
    }
}

fn render_snapshot(rc: &Rc<RefCell<MemPageInner>>, snap: &TelemetrySnapshot) {
    {
        let mut st = rc.borrow_mut();
        let m = &snap.mem;
        let total = m.total_bytes;
        let in_use = m.used_bytes;
        let pct_used = m.used_pct();

        let hero_txt = if total > 0 {
            format!("{} total usable memory", fmt_bytes(total))
        } else {
            "No data yet".to_string()
        };
        set_text_if_changed(&st.hero_sub, &hero_txt);

        // 4 Summary cards
        set_text_if_changed(&st.card_in_use.0, &fmt_bytes(in_use));
        set_text_if_changed(
            &st.card_in_use.1,
            &if total > 0 {
                format!("{pct_used:.0}% of usable RAM")
            } else {
                "–".into()
            },
        );

        set_text_if_changed(&st.card_avail.0, &fmt_bytes(m.available_bytes));
        let reclaim_cache = m
            .cached_bytes
            .saturating_add(m.buffers_bytes)
            .saturating_add(m.sreclaimable_bytes)
            .saturating_sub(m.shmem_bytes)
            .min(m.available_bytes);
        set_text_if_changed(
            &st.card_avail.1,
            &format!("{} cached", fmt_bytes(reclaim_cache)),
        );

        let (psi_lbl, psi_tone) = classify_psi_pressure(m.psi_some_avg10, m.psi_full_avg10);
        if st.psi_pill.text() != psi_lbl {
            set_pill_tone(&st.psi_pill, psi_lbl, psi_tone);
        }
        match m.psi_some_avg10 {
            Some(p) => {
                set_text_if_changed(&st.card_psi.0, &format!("{p:.2}%"));
                set_text_if_changed(&st.card_psi.1, "Some tasks · 10 s avg");
                st.psi_note.set_visible(false);
            }
            None => {
                set_text_if_changed(&st.card_psi.0, "–");
                set_text_if_changed(&st.card_psi.1, "PSI unavailable");
                set_text_if_changed(
                    &st.psi_note,
                    "Memory stalls are not measured: PSI not reported.",
                );
                st.psi_note.set_visible(true);
            }
        }

        if m.swap_total_bytes == 0 {
            set_text_if_changed(&st.card_swap.0, "No swap configured");
            set_text_if_changed(&st.card_swap.1, "");
        } else {
            set_text_if_changed(&st.card_swap.0, &fmt_bytes(m.swap_used_bytes));
            let zram_orig: u64 = m.zram_devices.iter().map(|d| d.orig_bytes).sum();
            let zram_mem: u64 = m.zram_devices.iter().map(|d| d.mem_used_total).sum();
            let swap_sub = if zram_orig > 0 && zram_mem > 0 {
                format!(
                    "of {} · {:.1}× zram",
                    fmt_bytes(m.swap_total_bytes),
                    (zram_orig as f64) / (zram_mem as f64)
                )
            } else {
                format!("of {} configured", fmt_bytes(m.swap_total_bytes))
            };
            set_text_if_changed(&st.card_swap.1, &swap_sub);
        }

        // Composition bar
        st.comp_bar.set_sample(compute_memory_composition(m));
        let comp_sum_txt = if total > 0 {
            format!("{} used of {}", fmt_bytes(in_use), fmt_bytes(total))
        } else {
            "–".into()
        };
        set_text_if_changed(&st.comp_summary, &comp_sum_txt);

        // Update y_fixed and ceiling line only when total RAM changes
        if total > 0 && total != st.last_total_bytes {
            st.last_total_bytes = total;
            let total_gib = (total as f64) / GIB;
            st.ram_chart.set_y_fixed(Some((0.0, total_gib)));
            if st.view == RamView::Usage {
                st.ram_chart.set_reference_lines(vec![ChartRefLine {
                    value: total_gib,
                    label: Some(format!("{total_gib:.1} GiB total")),
                    color: "muted",
                    dashed: true,
                }]);
            }
        }

        // Compressed memory (zram + zswap)
        if m.zram_devices.is_empty() {
            st.zram_val.set_text("–");
        } else {
            let ztxt = m
                .zram_devices
                .iter()
                .map(|d| {
                    format!(
                        "{}: {} stored (compressed to {}, {} of RAM)",
                        d.name,
                        fmt_bytes(d.orig_bytes),
                        fmt_bytes(d.compr_bytes),
                        fmt_bytes(d.mem_used_total),
                    )
                })
                .collect::<Vec<_>>()
                .join(" · ");
            st.zram_val.set_text(&ztxt);
        }
        let zswap_txt = match (m.zswap_stored_bytes, m.zswap_pool_bytes) {
            (Some(s), Some(p)) if s > 0 || p > 0 => {
                format!("{} in {}", fmt_bytes(s), fmt_bytes(p))
            }
            (Some(0), Some(0)) => "off".into(),
            _ => "not reported".into(),
        };
        st.zswap_val.set_text(&zswap_txt);

        // 18-field System memory details (grouped)
        let inact_anon = m.anon_bytes.saturating_sub(m.active_anon_bytes);
        let inact_file = m.file_bytes.saturating_sub(m.active_file_bytes);
        let set_det = |k: &str, v: &str| {
            if let Some(lbl) = st.detail_vals.get(k) {
                set_text_if_changed(lbl, v);
            }
        };
        set_det("total", &fmt_bytes(m.total_bytes));
        set_det("available", &fmt_bytes(m.available_bytes));
        set_det(
            "anon",
            &format!(
                "{} · {}",
                fmt_bytes(m.active_anon_bytes),
                fmt_bytes(inact_anon)
            ),
        );
        set_det(
            "file",
            &format!(
                "{} · {}",
                fmt_bytes(m.active_file_bytes),
                fmt_bytes(inact_file)
            ),
        );
        set_det("shmem", &fmt_bytes(m.shmem_bytes));
        set_det("slab", &fmt_bytes(m.slab_bytes));
        set_det("sreclaim", &fmt_bytes(m.sreclaimable_bytes));
        set_det("sunreclaim", &fmt_bytes(m.sunreclaim_bytes));
        set_det("buffers", &fmt_bytes(m.buffers_bytes));
        set_det("cached", &fmt_bytes(m.cached_bytes));
        set_det("dirty", &fmt_bytes(m.dirty_bytes));
        set_det("writeback", &fmt_bytes(m.writeback_bytes));
        set_det("pagetables", &fmt_bytes(m.page_tables_bytes));
        set_det("kstack", &fmt_bytes(m.kernel_stack_bytes));
        set_det("swap_cached", &fmt_bytes(m.swap_cached_bytes));
        set_det(
            "committed",
            &format!(
                "{} of {}",
                fmt_bytes(m.committed_as_bytes),
                fmt_bytes(m.commit_limit_bytes)
            ),
        );
        set_det(
            "dimm_temp",
            &m.dimm_temp_c
                .map(|t| fmt_temp(Some(t), &st.temp_unit))
                .unwrap_or_else(|| "no sensor".into()),
        );
        let psi_pair = match (m.psi_some_avg10, m.psi_full_avg10) {
            (Some(s), Some(f)) => format!("{s:.2}% · {f:.2}%"),
            (Some(s), None) => format!("{s:.2}% · –"),
            _ => "–".into(),
        };
        set_det("psi", &psi_pair);
    }

    sync_charts(rc);
    refresh_readout(rc);
}

impl PageWidget for MemoryPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn wants_processes(&self) -> bool {
        self.inner.borrow().app_open
    }

    fn wants_vmstat(&self) -> bool {
        true
    }

    fn on_shown(&mut self) {
        {
            let mut st = self.inner.borrow_mut();
            st.shown = true;
        }
        sync_charts(&self.inner);
        refresh_readout(&self.inner);
    }

    fn on_hidden(&mut self) {
        let mut st = self.inner.borrow_mut();
        st.shown = false;
        if !st.app_open {
            st.last_apps.clear();
            st.last_apps.shrink_to_fit();
        }
    }

    fn on_disposed(&mut self) {
        let mut st = self.inner.borrow_mut();
        st.shown = false;
        st.last_apps.clear();
        st.last_apps.shrink_to_fit();
        st.last_snap = None;
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        {
            let mut st = self.inner.borrow_mut();
            st.temp_unit = temp_unit.to_string();
            st.last_snap = Some(snap.clone());
        }
        render_snapshot(&self.inner, snap);
    }

    fn on_processes(&mut self, _procs: &[ProcEntry], apps: &[AppMemoryRow]) {
        let should_refresh = {
            let mut st = self.inner.borrow_mut();
            if !st.app_open {
                return;
            }
            if st.app_baseline_t.is_none() && !apps.is_empty() {
                st.app_baseline_t = Some(Instant::now());
            }
            st.last_apps = apps.to_vec();
            true
        };
        if should_refresh {
            refresh_app_panel(&self.inner);
        }
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        let snap_opt = {
            let mut st = self.inner.borrow_mut();
            st.temp_unit = unit.to_string();
            st.last_snap.clone()
        };
        if let Some(snap) = snap_opt {
            render_snapshot(&self.inner, &snap);
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        let (duo_box, ram_controls, summary_grid, summary_cells, old_cols, old_lcols) = {
            let st = self.inner.borrow();
            (
                st.duo_box.clone(),
                st.ram_controls.clone(),
                st.summary_grid.clone(),
                st.summary_cells.clone(),
                st.summary_cols,
                st.legend_cols,
            )
        };
        duo_box.set_orientation(if level >= 1 {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        ram_controls.set_orientation(if level >= 2 {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });

        let new_cols = if level >= 1 { 2 } else { 4 };
        if new_cols != old_cols {
            for cell in &summary_cells {
                summary_grid.remove(cell);
            }
            for (i, cell) in summary_cells.iter().enumerate() {
                summary_grid.attach(cell, (i as i32) % new_cols, (i as i32) / new_cols, 1, 1);
            }
            self.inner.borrow_mut().summary_cols = new_cols;
        }

        let new_lcols = if level >= 3 { 1 } else { 2 };
        if new_lcols != old_lcols {
            self.inner.borrow_mut().legend_cols = new_lcols;
            rebuild_legend(&self.inner);
            refresh_readout(&self.inner);
        }
    }

    fn save_state(&self) -> Option<serde_json::Value> {
        let st = self.inner.borrow();
        let sel: Vec<&str> = st.sel.iter().map(|k| k.as_str()).collect();
        Some(json!({
            "view": st.view.as_str(),
            "range_s": st.range_s,
            "sel": sel,
            "comp_open": st.comp_toggle.is_active(),
            "det_open": st.det_toggle.is_active(),
            "app_open": st.app_toggle.is_active(),
            "app_mode": st.app_mode.as_str(),
        }))
    }

    fn restore_state(&mut self, state: serde_json::Value) {
        let Some(obj) = state.as_object() else {
            return;
        };
        if let Some(arr) = obj.get("sel").and_then(|v| v.as_array()) {
            let parsed: HashSet<BreakdownKey> = arr
                .iter()
                .filter_map(|v| v.as_str().and_then(BreakdownKey::from_str))
                .collect();
            if !parsed.is_empty() {
                self.inner.borrow_mut().sel = parsed;
            }
        }
        if let Some(r) = obj.get("range_s").and_then(|v| v.as_u64()) {
            let btn_opt = self.inner.borrow().range_btns.get(&(r as u32)).cloned();
            if let Some(btn) = btn_opt {
                btn.set_active(true);
            }
        }
        if let Some(v) = obj.get("view").and_then(|v| v.as_str()) {
            let btn_opt = self.inner.borrow().view_btns.get(v).cloned();
            if let Some(btn) = btn_opt {
                btn.set_active(true);
            }
        }
        if self.inner.borrow().view == RamView::Breakdown {
            apply_ram_view(&self.inner);
        }
        if let Some(comp) = obj.get("comp_open").and_then(|v| v.as_bool()) {
            let btn = self.inner.borrow().comp_toggle.clone();
            btn.set_active(comp);
        }
        if let Some(det) = obj.get("det_open").and_then(|v| v.as_bool()) {
            let btn = self.inner.borrow().det_toggle.clone();
            btn.set_active(det);
        }
        if let Some(mode) = obj.get("app_mode").and_then(|v| v.as_str()) {
            self.inner.borrow_mut().app_mode = if mode == "growth" {
                AppSortMode::Growth
            } else {
                AppSortMode::Size
            };
        }
        if obj.get("app_open").and_then(|v| v.as_bool()) == Some(true) {
            let btn = self.inner.borrow().app_toggle.clone();
            btn.set_active(true);
            let mode = self.inner.borrow().app_mode;
            let btns = self
                .inner
                .borrow()
                .app_panel
                .as_ref()
                .map(|p| (p.size_btn.clone(), p.growth_btn.clone()));
            if let Some((sb, gb)) = btns {
                if mode == AppSortMode::Growth {
                    gb.set_active(true);
                } else {
                    sb.set_active(true);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    pub(crate) fn resolve_selected_ts(
        times: &[f64],
        range_s: u32,
        pin_ts: &mut Option<f64>,
        hover_ts: &mut Option<f64>,
    ) -> Option<f64> {
        let Some(&last) = times.last() else {
            *pin_ts = None;
            *hover_ts = None;
            return None;
        };
        let first = *times.first().unwrap_or(&last);
        let earliest = first.max(last - f64::from(range_s));
        if let Some(pt) = *pin_ts {
            if earliest <= pt && pt <= last {
                return Some(pt);
            }
            *pin_ts = None;
        }
        if let Some(ht) = *hover_ts {
            if earliest <= ht && ht <= last {
                return Some(ht);
            }
            *hover_ts = None;
        }
        Some(last)
    }
    use crate::runtime::{SharedTelemetryStore, MEM_HISTORY_RING_CAP};
    use asusius_sys::sampler::TelemetrySnapshot;

    #[test]
    fn c4_pinned_sample_290s_behind_latest_remains_valid_at_2hz_5m_window() {
        let mut store = SharedTelemetryStore::default();
        const { assert!(MEM_HISTORY_RING_CAP >= 601) };
        let mut snap = TelemetrySnapshot::default();
        snap.mem.total_bytes = 16 * 1024 * 1024 * 1024;
        snap.mem.used_bytes = 8 * 1024 * 1024 * 1024;
        for step in 0..=600 {
            store.record(step as f64 * 0.5, &snap);
        }
        let (times, _) = store.mem_used_gib.to_slices();
        let mut pin = Some(10.0); // 290s behind latest = 300.0
        let mut hover = None;
        let sel = resolve_selected_ts(&times, 300, &mut pin, &mut hover);
        assert_eq!(sel, Some(10.0));
        assert_eq!(pin, Some(10.0));
    }
}
