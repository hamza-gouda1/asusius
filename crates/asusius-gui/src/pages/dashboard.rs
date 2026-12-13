// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Overview / Dashboard page (`can_park = false`) at 100% parity with `f532e93:dashboard.py`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use asusius_core::models::{CapStatus, Capability, GpuMode, GpuStatus, Profile};
use asusius_sys::sampler::{StaticSystemInfo, TelemetrySnapshot};
use asusius_sys::services::ServiceAction;
use gtk4::glib;
use gtk4::prelude::*;

use crate::chartmath::SeriesRing;
use crate::charts::{Chart, ChartConfig, ChartSeriesSpec};
use crate::pages::{hero_header, monitor_scroll_page, set_pill_tone, PageContext};
use crate::prefs::{load_prefs, save_prefs};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent, SharedTelemetryStore};
use crate::shell::PageWidget;
use crate::viewmodels::{
    fmt_bytes, fmt_duration, fmt_rate_bps, gpu_vendor_title, profile_display_info, temp_value,
};

const WINDOW_S: f64 = 120.0;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SetupAction {
    OpenAbout,
    StartDaemon,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ReadinessTarget {
    Gpu,
    Updates,
    Battery,
    QuietProfile,
    Fans,
    Performance,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct ReadinessSummary {
    badge: &'static str,
    tone: &'static str,
    line: String,
    primary_lbl: &'static str,
    primary_target: ReadinessTarget,
    secondary_lbl: Option<String>,
    secondary_target: Option<ReadinessTarget>,
}

fn short_dgpu_name(snap: &TelemetrySnapshot, static_info: Option<&StaticSystemInfo>) -> String {
    let raw = snap
        .dgpu
        .name
        .as_deref()
        .or_else(|| static_info.and_then(|s| s.dgpu_name.as_deref()))
        .unwrap_or("dGPU");
    let s = raw
        .replace("NVIDIA GeForce ", "")
        .replace(" Laptop GPU", "")
        .trim()
        .to_string();
    if s.is_empty() {
        "dGPU".into()
    } else {
        s
    }
}

fn compute_readiness(
    snap: Option<&TelemetrySnapshot>,
    static_info: Option<&StaticSystemInfo>,
    prof: Option<Profile>,
    charge_limit: Option<i64>,
    dgpu_culprits: Option<usize>,
    updates_count: Option<usize>,
    temp_unit: &str,
) -> ReadinessSummary {
    let Some(s) = snap else {
        return ReadinessSummary {
            badge: "Ready",
            tone: "ok",
            line: "Collecting live hardware telemetry…".into(),
            primary_lbl: "Tune power",
            primary_target: ReadinessTarget::Performance,
            secondary_lbl: None,
            secondary_target: None,
        };
    };

    let unit_sym = if temp_unit == "F" { "°F" } else { "°C" };
    let mut parts: Vec<String> = Vec::new();

    if let Some(p) = prof {
        let (title, _) = profile_display_info(Some(p.as_str()));
        parts.push(format!("{title} mode"));
    }

    let cpu_t = s.fans.cpu_temp_c.or(s.cpu.temp_c);
    let mut is_alert = false;
    let mut is_warn = false;
    if let Some(tc) = cpu_t {
        let t_disp = temp_value(tc, temp_unit).round();
        if s.cpu.throttle_active || tc >= 88.0 {
            is_alert = true;
            parts.push(format!("Hot ({t_disp:.0} {unit_sym})"));
        } else if tc >= 72.0 {
            is_warn = true;
            parts.push(format!("Warm ({t_disp:.0} {unit_sym})"));
        } else {
            parts.push(format!("Cool ({t_disp:.0} {unit_sym})"));
        }
    }

    let discharging = s
        .battery
        .status
        .as_deref()
        .is_some_and(|st| st.eq_ignore_ascii_case("discharging"));
    if s.battery.present {
        if let Some(lim) = charge_limit.or(s.battery.charge_limit).filter(|&l| l <= 85) {
            parts.push(format!("Battery protected at {lim}%"));
        } else if let Some(pct) = s.battery.percent {
            if pct <= 20 && discharging {
                is_warn = true;
                parts.push(format!("Low battery ({pct}%)"));
            } else {
                parts.push(format!("Battery {pct}%"));
            }
        }
    }

    let mut dgpu_awake = false;
    if s.dgpu.present {
        let dname = short_dgpu_name(s, static_info);
        let rt = s.dgpu.runtime_status.as_deref().unwrap_or("");
        let sl = s.dgpu.state_label.as_deref().unwrap_or("");
        if sl == "lost" || rt == "error" {
            is_alert = true;
            parts.push(format!("{dname} unavailable"));
        } else if rt == "suspended" || sl == "suspended" {
            parts.push(format!("{dname} sleeping"));
        } else if rt == "active" || sl == "awake" {
            dgpu_awake = true;
            if discharging {
                is_warn = true;
            }
            if let Some(n) = dgpu_culprits.filter(|&c| c > 0) {
                parts.push(format!(
                    "{dname} awake ({n} app{})",
                    if n == 1 { "" } else { "s" }
                ));
            } else {
                parts.push(format!("{dname} awake"));
            }
        }
    }

    let (badge, tone) = if is_alert {
        ("Hot / Alert", "err")
    } else if is_warn {
        ("Attention", "warn")
    } else {
        ("Ready", "ok")
    };

    let (primary_lbl, primary_target) = if dgpu_awake && discharging {
        ("Check GPU sleep", ReadinessTarget::Gpu)
    } else if s.cpu.throttle_active || cpu_t.is_some_and(|t| t >= 85.0) {
        if prof != Some(Profile::Quiet) {
            ("Switch to Quiet", ReadinessTarget::QuietProfile)
        } else {
            ("Open Fan Curves", ReadinessTarget::Fans)
        }
    } else if dgpu_awake {
        ("GPU activity", ReadinessTarget::Gpu)
    } else if charge_limit
        .or(s.battery.charge_limit)
        .is_none_or(|l| l > 90)
        && s.battery.present
    {
        ("Protect battery", ReadinessTarget::Battery)
    } else {
        ("Tune power", ReadinessTarget::Performance)
    };

    let (secondary_lbl, secondary_target) = match updates_count {
        Some(n) if n > 0 && primary_target != ReadinessTarget::Updates => (
            Some(format!("{n} update{}", if n == 1 { "" } else { "s" })),
            Some(ReadinessTarget::Updates),
        ),
        _ if primary_target != ReadinessTarget::Fans && is_warn => {
            (Some("Adjust fans".into()), Some(ReadinessTarget::Fans))
        }
        _ => (None, None),
    };

    ReadinessSummary {
        badge,
        tone,
        line: parts.join(" · "),
        primary_lbl,
        primary_target,
        secondary_lbl,
        secondary_target,
    }
}

struct MiniMetric {
    val: gtk4::Label,
    cap: gtk4::Label,
}

struct MetricCard {
    box_: gtk4::Box,
    title: gtk4::Label,
    badge: gtk4::Label,
    value: gtk4::Label,
    unit: gtk4::Label,
    extra: gtk4::Box,
    chart: Chart,
    foot: gtk4::Label,
    minis: Vec<MiniMetric>,
}

impl MetricCard {
    fn new(
        title_txt: &str,
        icon_name: &str,
        cfg: ChartConfig,
        series: Vec<ChartSeriesSpec>,
    ) -> Self {
        let box_ = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        box_.add_css_class("tile");
        box_.add_css_class("metric-card");

        let head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let img = gtk4::Image::from_icon_name(icon_name);
        img.add_css_class("tile-icon");
        head.append(&img);

        let title = gtk4::Label::new(Some(title_txt));
        title.add_css_class("tile-title");
        title.set_xalign(0.0);
        title.set_hexpand(true);
        title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        head.append(&title);

        let badge = gtk4::Label::new(None);
        badge.add_css_class("pill");
        badge.set_visible(false);
        head.append(&badge);

        let go = gtk4::Image::from_icon_name("go-next-symbolic");
        go.add_css_class("card-go");
        head.append(&go);
        box_.append(&head);

        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        row.set_margin_top(4);
        let value = gtk4::Label::new(Some("–"));
        value.add_css_class("stat-value");
        value.set_xalign(0.0);
        let unit = gtk4::Label::new(None);
        unit.add_css_class("stat-unit");
        unit.set_valign(gtk4::Align::End);
        unit.set_visible(false);
        let extra = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        extra.set_halign(gtk4::Align::End);
        extra.set_hexpand(true);
        extra.set_valign(gtk4::Align::End);
        row.append(&value);
        row.append(&unit);
        row.append(&extra);
        box_.append(&row);

        let chart = Chart::new(cfg, series, 220, 112);
        chart.widget().set_margin_top(6);
        box_.append(chart.widget());

        let foot = gtk4::Label::new(None);
        foot.add_css_class("stat-sub");
        foot.add_css_class("numeric");
        foot.set_xalign(0.0);
        foot.set_wrap(true);
        foot.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        foot.set_max_width_chars(30);
        foot.set_margin_top(4);
        box_.append(&foot);

        Self {
            box_,
            title,
            badge,
            value,
            unit,
            extra,
            chart,
            foot,
            minis: Vec::new(),
        }
    }

    fn add_mini(&mut self, caption: &str, tooltip: &str) -> usize {
        let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let val = gtk4::Label::new(Some("–"));
        val.add_css_class("mini-value");
        val.add_css_class("numeric");
        val.set_xalign(1.0);
        let cap = gtk4::Label::new(Some(caption));
        cap.add_css_class("mini-label");
        cap.set_xalign(1.0);
        cap.set_max_width_chars(12);
        cap.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        cap.set_tooltip_text(Some(tooltip));
        bx.append(&val);
        bx.append(&cap);
        self.extra.append(&bx);
        let idx = self.minis.len();
        self.minis.push(MiniMetric { val, cap });
        idx
    }

    fn set_mini(&self, idx: usize, txt: &str) {
        if let Some(m) = self.minis.get(idx) {
            if m.val.text() != txt {
                m.val.set_text(txt);
            }
        }
    }

    fn set_mini_cap(&self, idx: usize, txt: &str) {
        if let Some(m) = self.minis.get(idx) {
            if m.cap.text() != txt {
                m.cap.set_text(txt);
            }
        }
    }

    fn set_value(&self, val: &str, unit_txt: &str) {
        if self.value.text() != val {
            self.value.set_text(val);
        }
        if self.unit.text() != unit_txt {
            self.unit.set_text(unit_txt);
        }
        self.unit.set_visible(!unit_txt.is_empty());
        if matches!(val, "Unavailable" | "Sleeping" | "Asleep" | "Lost" | "Idle") {
            self.value.add_css_class("stat-status");
        } else {
            self.value.remove_css_class("stat-status");
        }
    }

    fn set_badge(&self, text: Option<&str>, css: &str) {
        match text {
            Some(t) if !t.is_empty() => {
                self.badge.set_visible(true);
                if self.badge.text() != t {
                    self.badge.set_text(t);
                }
                for cls in ["accent", "gold"] {
                    if cls == css {
                        self.badge.add_css_class(cls);
                    } else {
                        self.badge.remove_css_class(cls);
                    }
                }
            }
            _ => {
                self.badge.set_visible(false);
                self.badge.set_text("");
                self.badge.remove_css_class("accent");
                self.badge.remove_css_class("gold");
            }
        }
    }

    fn set_foot(&self, text: &str) {
        if self.foot.text() != text {
            self.foot.set_text(text);
        }
    }
}

struct QuickPill {
    btn: gtk4::Button,
    icon: gtk4::Image,
    label: gtk4::Label,
}

impl QuickPill {
    fn set_visible(&self, vis: bool) {
        if let Some(child) = self.btn.parent() {
            child.set_visible(vis);
        } else {
            self.btn.set_visible(vis);
        }
    }
}

fn make_pill(
    flow: &gtk4::FlowBox,
    icon_name: &str,
    extra_css: &[&str],
    tooltip: &str,
    label_numeric: bool,
) -> QuickPill {
    let btn = gtk4::Button::new();
    btn.add_css_class("quick-pill");
    for cls in extra_css {
        btn.add_css_class(cls);
    }
    btn.set_tooltip_text(Some(tooltip));
    let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let icon = gtk4::Image::from_icon_name(icon_name);
    let label = gtk4::Label::new(None);
    if label_numeric {
        label.add_css_class("numeric");
    }
    bx.append(&icon);
    bx.append(&label);
    btn.set_child(Some(&bx));
    flow.insert(&btn, -1);
    if let Some(parent) = btn.parent() {
        parent.set_focusable(false);
    }
    QuickPill { btn, icon, label }
}

fn ring_window_stats(ring: &SeriesRing, latest_t: f64, window_s: f64) -> Option<(f64, f64)> {
    let (times, vals) = ring.to_slices();
    let cutoff = latest_t - window_s;
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    let mut any = false;
    for (&t, &v) in times.iter().zip(vals.iter()) {
        if t >= cutoff && v.is_finite() {
            lo = lo.min(v);
            hi = hi.max(v);
            any = true;
        }
    }
    any.then_some((lo, hi))
}

fn compact_cfg(y_fixed: Option<(f64, f64)>, y_floor: Option<f64>, min_span: f64) -> ChartConfig {
    ChartConfig {
        window_s: WINDOW_S,
        sample_interval_s: 1.0,
        y_fixed,
        y_floor,
        min_span,
        unit_suffix: String::new(),
        compact: true,
        stacked: false,
        dense_grid: false,
        monitor: false,
        tooltip: false,
        use_max: true,
    }
}

fn split_rate(bps: f64) -> (String, String) {
    let s = fmt_rate_bps(bps);
    if let Some((num, unit)) = s.split_once(' ') {
        (num.to_string(), unit.to_string())
    } else {
        (s, String::new())
    }
}

fn gpu_mode_pill_label(mode: GpuMode) -> &'static str {
    match mode {
        GpuMode::Hybrid => "Hybrid graphics",
        GpuMode::Integrated => "Integrated graphics",
        GpuMode::NvidiaNoModeset => "No-modeset graphics",
        GpuMode::Vfio => "VFIO graphics",
        GpuMode::AsusEgpu => "eGPU graphics",
        GpuMode::AsusMuxDgpu => "Dedicated graphics",
        GpuMode::None => "Unknown graphics",
    }
}

pub struct DashboardPage {
    root: gtk4::ScrolledWindow,
    ctx: PageContext,
    caption_lbl: gtk4::Label,
    pill_prof: QuickPill,
    pill_gpu: QuickPill,
    pill_bat: QuickPill,
    pill_therm: QuickPill,
    setup_card: gtk4::Box,
    setup_icon: gtk4::Image,
    setup_title: gtk4::Label,
    setup_body: gtk4::Label,
    setup_btn: gtk4::Button,
    setup_action: Rc<RefCell<Option<SetupAction>>>,
    readiness_card: gtk4::Box,
    readiness_badge: gtk4::Label,
    readiness_lbl: gtk4::Label,
    readiness_btns: gtk4::Box,
    readiness_btn1: gtk4::Button,
    readiness_btn2: gtk4::Button,
    readiness_target1: Rc<Cell<ReadinessTarget>>,
    readiness_target2: Rc<Cell<Option<ReadinessTarget>>>,
    dgpu_culprit_count: Option<usize>,
    dgpu_culprits_requested: bool,
    updates_count: Option<usize>,
    cpu_card: MetricCard,
    mem_card: MetricCard,
    dgpu_card: MetricCard,
    igpu_card: MetricCard,
    fan_cpu_card: MetricCard,
    fan_gpu_card: MetricCard,
    disk_card: MetricCard,
    net_card: MetricCard,
    bat_card: MetricCard,
    profile_state: Rc<RefCell<Option<Profile>>>,
    gpu_status: Rc<RefCell<Option<GpuStatus>>>,
    charge_limit: Rc<Cell<Option<i64>>>,
    toggling_bat: Rc<Cell<bool>>,
    last_caps: Rc<RefCell<Option<BTreeMap<Capability, CapStatus>>>>,
    last_daemon: Rc<RefCell<Option<DaemonStatus>>>,
    last_static: Option<StaticSystemInfo>,
    last_snap: Option<TelemetrySnapshot>,
    battery_health_pct: Option<f64>,
    temp_unit: String,
    fake_mode: bool,
}

impl DashboardPage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
        let fake_mode = std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
            || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some();

        let (hdr, _title_lbl, caption_lbl, _pills_hdr) =
            hero_header("Overview", "Live readings, last two minutes");
        root_box.append(&hdr);

        // Laptop Readiness cockpit bar
        let readiness_card = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        readiness_card.add_css_class("readiness-card");
        readiness_card.add_css_class("tone-ok");
        readiness_card.set_valign(gtk4::Align::Center);

        let readiness_left = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        readiness_left.set_hexpand(true);
        readiness_left.set_valign(gtk4::Align::Center);
        let readiness_badge = gtk4::Label::new(Some("Ready"));
        readiness_badge.add_css_class("pill");
        readiness_badge.add_css_class("ok");
        readiness_badge.set_valign(gtk4::Align::Center);
        let readiness_lbl = gtk4::Label::new(Some("Collecting live hardware telemetry…"));
        readiness_lbl.add_css_class("readiness-summary");
        readiness_lbl.set_xalign(0.0);
        readiness_lbl.set_hexpand(true);
        readiness_lbl.set_wrap(true);
        readiness_lbl.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        readiness_left.append(&readiness_badge);
        readiness_left.append(&readiness_lbl);
        readiness_card.append(&readiness_left);

        let readiness_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        readiness_btns.set_valign(gtk4::Align::Center);
        let readiness_btn1 = gtk4::Button::with_label("Tune power");
        readiness_btn1.add_css_class("pill-button");
        let readiness_btn2 = gtk4::Button::with_label("Updates");
        readiness_btn2.add_css_class("pill-button");
        readiness_btn2.set_visible(false);
        readiness_btns.append(&readiness_btn1);
        readiness_btns.append(&readiness_btn2);
        readiness_card.append(&readiness_btns);
        root_box.append(&readiness_card);

        // 4 clickable .quick-pill buttons
        let pills_flow = gtk4::FlowBox::new();
        pills_flow.set_selection_mode(gtk4::SelectionMode::None);
        pills_flow.set_homogeneous(false);
        pills_flow.set_min_children_per_line(1);
        pills_flow.set_max_children_per_line(6);
        pills_flow.set_column_spacing(8);
        pills_flow.set_row_spacing(6);
        pills_flow.set_halign(gtk4::Align::Fill);

        let pill_prof = make_pill(
            &pills_flow,
            "power-profile-balanced-symbolic",
            &["accent"],
            "Power profile — click to cycle mode",
            false,
        );
        let pill_gpu = make_pill(
            &pills_flow,
            "applications-graphics-symbolic",
            &[],
            "Click to change GPU mode",
            false,
        );
        let pill_bat = make_pill(
            &pills_flow,
            "battery-level-80-symbolic",
            &[],
            "Click to toggle 80% / 100% battery charge limit",
            false,
        );
        let pill_therm = make_pill(
            &pills_flow,
            "weather-windy-symbolic",
            &["gold"],
            "Open Fans & temperatures monitor",
            true,
        );
        pill_prof.set_visible(false);
        pill_gpu.set_visible(false);
        pill_bat.set_visible(false);
        pill_therm.set_visible(false);
        root_box.append(&pills_flow);

        // Dismissible .setup-card readiness banner
        let setup_card = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        setup_card.add_css_class("setup-card");
        setup_card.set_valign(gtk4::Align::Center);
        setup_card.set_visible(false);

        let setup_icon = gtk4::Image::from_icon_name("dialog-information-symbolic");
        setup_icon.set_valign(gtk4::Align::Start);
        setup_card.append(&setup_icon);

        let stexts = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        stexts.set_hexpand(true);
        let setup_title = gtk4::Label::new(None);
        setup_title.add_css_class("panel-title");
        setup_title.set_xalign(0.0);
        setup_title.set_wrap(true);
        setup_title.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        let setup_body = gtk4::Label::new(None);
        setup_body.add_css_class("section-caption");
        setup_body.set_xalign(0.0);
        setup_body.set_wrap(true);
        setup_body.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        stexts.append(&setup_title);
        stexts.append(&setup_body);
        setup_card.append(&stexts);

        let setup_btn = gtk4::Button::new();
        setup_btn.add_css_class("pill-button");
        setup_btn.set_valign(gtk4::Align::Center);
        setup_card.append(&setup_btn);

        let dismiss_btn = gtk4::Button::from_icon_name("window-close-symbolic");
        dismiss_btn.set_valign(gtk4::Align::Start);
        dismiss_btn.set_tooltip_text(Some("Dismiss setup hint"));
        dismiss_btn.add_css_class("flat");
        dismiss_btn.add_css_class("circular");
        setup_card.append(&dismiss_btn);
        root_box.append(&setup_card);

        // 9 MetricCards in a 3-column FlowBox
        let mut cpu_card = MetricCard::new(
            "Processor",
            "computer-symbolic",
            compact_cfg(Some((0.0, 100.0)), Some(0.0), 10.0),
            vec![ChartSeriesSpec::new("CPU", "primary", true, false)],
        );
        cpu_card.chart.set_formatter(|v| format!("{v:.0}%"));
        cpu_card.add_mini("°C pkg", "CPU package temperature");
        cpu_card.add_mini("GHz avg", "CPU average frequency");

        let mut mem_card = MetricCard::new(
            "Memory",
            "media-flash-symbolic",
            compact_cfg(None, Some(0.0), 16.0),
            vec![ChartSeriesSpec::new("In use", "primary", true, false)],
        );
        mem_card.chart.set_formatter(|v| {
            if (v - v.round()).abs() < 0.05 {
                format!("{v:.0} G")
            } else {
                format!("{v:.1} G")
            }
        });
        mem_card.add_mini("GiB swap", "Swap used");
        mem_card.add_mini("GiB avail", "Available memory");

        let mut dgpu_card = MetricCard::new(
            "NVIDIA graphics",
            "applications-graphics-symbolic",
            compact_cfg(Some((0.0, 100.0)), Some(0.0), 10.0),
            vec![ChartSeriesSpec::new("dGPU", "primary", true, false)],
        );
        dgpu_card.chart.set_formatter(|v| format!("{v:.0}%"));
        dgpu_card.add_mini("°C", "GPU temperature");
        dgpu_card.add_mini("W", "GPU power draw");

        let mut igpu_card = MetricCard::new(
            "Intel graphics",
            "video-display-symbolic",
            compact_cfg(Some((0.0, 100.0)), Some(0.0), 10.0),
            vec![ChartSeriesSpec::new("iGPU", "primary", true, false)],
        );
        igpu_card.chart.set_formatter(|v| format!("{v:.0}%"));
        igpu_card.add_mini("MHz", "GPU frequency");
        igpu_card.add_mini("% awake", "GPU awake share");

        let mut fan_cpu_card = MetricCard::new(
            "CPU fan",
            "weather-windy-symbolic",
            compact_cfg(Some((0.0, 7000.0)), Some(0.0), 1000.0),
            vec![ChartSeriesSpec::new("CPU fan", "primary", true, false)],
        );
        fan_cpu_card
            .chart
            .set_formatter(|v| format!("{:.0}k", v / 1000.0));
        fan_cpu_card.add_mini("°C cpu", "CPU temperature");

        let mut fan_gpu_card = MetricCard::new(
            "GPU fan",
            "weather-windy-symbolic",
            compact_cfg(Some((0.0, 7000.0)), Some(0.0), 1000.0),
            vec![ChartSeriesSpec::new("GPU fan", "gold", true, false)],
        );
        fan_gpu_card
            .chart
            .set_formatter(|v| format!("{:.0}k", v / 1000.0));
        fan_gpu_card.add_mini("°C gpu", "GPU temperature");

        let mut disk_card = MetricCard::new(
            "Storage",
            "drive-harddisk-solidstate-symbolic",
            compact_cfg(None, Some(0.0), 1_000_000.0),
            vec![
                ChartSeriesSpec::new("read", "primary", true, false),
                ChartSeriesSpec::new("write", "gold", false, false),
            ],
        );
        disk_card.chart.set_formatter(fmt_rate_bps);
        disk_card.add_mini("write", "Disk write rate");
        disk_card.add_mini("°C", "Disk temperature");

        let mut net_card = MetricCard::new(
            "Network",
            "network-transmit-receive-symbolic",
            compact_cfg(None, Some(0.0), 1_000_000.0),
            vec![
                ChartSeriesSpec::new("down", "primary", true, false),
                ChartSeriesSpec::new("up", "gold", false, false),
            ],
        );
        net_card.chart.set_formatter(fmt_rate_bps);
        net_card.add_mini("up", "Network upload rate");

        let mut bat_card = MetricCard::new(
            "Battery",
            "battery-level-80-symbolic",
            compact_cfg(None, Some(0.0), 60.0),
            vec![ChartSeriesSpec::new("Power", "primary", true, false)],
        );
        bat_card.chart.set_formatter(|v| {
            if (v - v.round()).abs() < 0.05 {
                format!("{v:.0} W")
            } else {
                format!("{v:.1} W")
            }
        });
        bat_card.add_mini("% charge", "Battery charge");
        bat_card.add_mini("% health", "Battery health");

        let flow = gtk4::FlowBox::new();
        flow.set_selection_mode(gtk4::SelectionMode::None);
        flow.set_homogeneous(true);
        flow.set_max_children_per_line(3);
        flow.set_min_children_per_line(1);
        flow.set_column_spacing(14);
        flow.set_row_spacing(14);
        flow.set_activate_on_single_click(true);

        let card_keys: [&'static str; 9] = [
            "cpu", "memory", "dgpu", "igpu", "fanmon", "fanmon", "storage", "network", "battery",
        ];
        for card in [
            &cpu_card,
            &mem_card,
            &dgpu_card,
            &igpu_card,
            &fan_cpu_card,
            &fan_gpu_card,
            &disk_card,
            &net_card,
            &bat_card,
        ] {
            flow.insert(&card.box_, -1);
            if let Some(child) = card.box_.parent() {
                child.add_css_class("card-child");
            }
        }
        let nav_flow = Rc::clone(&ctx.navigate);
        flow.connect_child_activated(move |_, ch| {
            let idx = ch.index();
            if idx >= 0 {
                if let Some(&key) = card_keys.get(idx as usize) {
                    nav_flow(key);
                }
            }
        });
        root_box.append(&flow);

        let profile_state = Rc::new(RefCell::new(None));
        let gpu_status = Rc::new(RefCell::new(None));
        let charge_limit = Rc::new(Cell::new(None));
        let toggling_bat = Rc::new(Cell::new(false));
        let setup_action = Rc::new(RefCell::new(None));
        let readiness_target1 = Rc::new(Cell::new(ReadinessTarget::Performance));
        let readiness_target2 = Rc::new(Cell::new(None));
        let last_caps = Rc::new(RefCell::new(None));
        let last_daemon = Rc::new(RefCell::new(None));

        // Wire Readiness cockpit buttons
        {
            let t1 = Rc::clone(&readiness_target1);
            let nav = Rc::clone(&ctx.navigate);
            let hub = Rc::clone(&ctx.hub);
            readiness_btn1.connect_clicked(move |_| match t1.get() {
                ReadinessTarget::Gpu => nav("gpu"),
                ReadinessTarget::Updates => nav("updates"),
                ReadinessTarget::Battery => nav("battery"),
                ReadinessTarget::Fans => nav("fans"),
                ReadinessTarget::Performance => nav("performance"),
                ReadinessTarget::QuietProfile => hub.send(GuiCommand::SetProfile(Profile::Quiet)),
            });
        }
        {
            let t2 = Rc::clone(&readiness_target2);
            let nav = Rc::clone(&ctx.navigate);
            let hub = Rc::clone(&ctx.hub);
            readiness_btn2.connect_clicked(move |_| match t2.get() {
                Some(ReadinessTarget::Gpu) => nav("gpu"),
                Some(ReadinessTarget::Updates) => nav("updates"),
                Some(ReadinessTarget::Battery) => nav("battery"),
                Some(ReadinessTarget::Fans) => nav("fans"),
                Some(ReadinessTarget::Performance) => nav("performance"),
                Some(ReadinessTarget::QuietProfile) => {
                    hub.send(GuiCommand::SetProfile(Profile::Quiet))
                }
                None => {}
            });
        }

        // Wire quick pills
        {
            let ps = Rc::clone(&profile_state);
            let hub = Rc::clone(&ctx.hub);
            pill_prof.btn.connect_clicked(move |_| {
                let cur = *ps.borrow();
                let next = match cur {
                    Some(Profile::Quiet) => Profile::Balanced,
                    Some(Profile::Balanced) => Profile::Performance,
                    Some(Profile::Performance) => Profile::Quiet,
                    None => Profile::Balanced,
                };
                hub.send(GuiCommand::SetProfile(next));
            });
        }
        {
            let nav = Rc::clone(&ctx.navigate);
            pill_gpu.btn.connect_clicked(move |_| nav("gpu"));
        }
        {
            let lim_c = Rc::clone(&charge_limit);
            let tog_c = Rc::clone(&toggling_bat);
            let hub = Rc::clone(&ctx.hub);
            let nav = Rc::clone(&ctx.navigate);
            pill_bat.btn.connect_clicked(move |_| {
                if tog_c.get() {
                    return;
                }
                let Some(cur) = lim_c.get() else {
                    nav("battery");
                    return;
                };
                let target = if cur < 95 { 100 } else { 80 };
                tog_c.set(true);
                lim_c.set(Some(target));
                hub.send(GuiCommand::SetChargeLimit(target));
            });
        }
        {
            let nav = Rc::clone(&ctx.navigate);
            pill_therm.btn.connect_clicked(move |_| nav("fanmon"));
        }

        // Wire readiness setup card
        {
            let act_r = Rc::clone(&setup_action);
            let hub = Rc::clone(&ctx.hub);
            let nav = Rc::clone(&ctx.navigate);
            setup_btn.connect_clicked(glib::clone!(
                #[weak]
                setup_btn,
                move |_| {
                    let act = *act_r.borrow();
                    match act {
                        Some(SetupAction::OpenAbout) => nav("about"),
                        Some(SetupAction::StartDaemon) => {
                            setup_btn.set_sensitive(false);
                            hub.send(GuiCommand::ControlAsusiusd(ServiceAction::Start));
                        }
                        None => {}
                    }
                }
            ));
        }
        {
            dismiss_btn.connect_clicked(glib::clone!(
                #[weak]
                setup_card,
                move |_| {
                    let mut p = load_prefs();
                    p.dismissed_setup = true;
                    let _ = save_prefs(&p);
                    setup_card.set_visible(false);
                }
            ));
        }

        let temp_unit = load_prefs().temp_unit;

        let mut page = Self {
            root: monitor_scroll_page(&root_box),
            ctx,
            caption_lbl,
            pill_prof,
            pill_gpu,
            pill_bat,
            pill_therm,
            setup_card,
            setup_icon,
            setup_title,
            setup_body,
            setup_btn,
            setup_action,
            readiness_card,
            readiness_badge,
            readiness_lbl,
            readiness_btns,
            readiness_btn1,
            readiness_btn2,
            readiness_target1,
            readiness_target2,
            dgpu_culprit_count: None,
            dgpu_culprits_requested: false,
            updates_count: None,
            cpu_card,
            mem_card,
            dgpu_card,
            igpu_card,
            fan_cpu_card,
            fan_gpu_card,
            disk_card,
            net_card,
            bat_card,
            profile_state,
            gpu_status,
            charge_limit,
            toggling_bat,
            last_caps,
            last_daemon,
            last_static: None,
            last_snap: None,
            battery_health_pct: None,
            temp_unit,
            fake_mode,
        };
        page.sync_temp_labels();
        page.sync_charts_from_store();
        page
    }

    fn sync_temp_labels(&self) {
        let u = if self.temp_unit == "F" { "°F" } else { "°C" };
        self.cpu_card.set_mini_cap(0, &format!("{u} pkg"));
        self.dgpu_card.set_mini_cap(0, u);
        self.fan_cpu_card.set_mini_cap(0, &format!("{u} cpu"));
        self.fan_gpu_card.set_mini_cap(0, &format!("{u} gpu"));
        self.disk_card.set_mini_cap(1, u);
    }

    fn fmt_temp_num(&self, c: Option<f64>) -> String {
        match c {
            Some(v) if v.is_finite() => format!("{:.0}", temp_value(v, &self.temp_unit)),
            _ => "–".into(),
        }
    }

    fn fmt_temp_full(&self, c: Option<f64>) -> String {
        let u = if self.temp_unit == "F" { "°F" } else { "°C" };
        match c {
            Some(v) if v.is_finite() => format!("{:.0} {u}", temp_value(v, &self.temp_unit)),
            _ => "–".into(),
        }
    }

    fn sync_charts_from_store(&mut self) {
        let arc = self.ctx.hub.telemetry_store();
        let Ok(store) = arc.lock() else {
            return;
        };
        self.sync_charts_with_store(&store);
    }

    fn sync_charts_with_store(&self, store: &SharedTelemetryStore) {
        self.cpu_card.chart.sync_from_rings(&[&store.cpu_total]);
        self.mem_card.chart.sync_from_rings(&[&store.mem_used_gib]);
        self.dgpu_card.chart.sync_from_rings(&[&store.dgpu_util]);
        self.igpu_card.chart.sync_from_rings(&[&store.igpu_util]);
        self.fan_cpu_card.chart.sync_from_rings(&[&store.fan_cpu]);
        self.fan_gpu_card.chart.sync_from_rings(&[&store.fan_gpu]);
        self.disk_card
            .chart
            .sync_from_rings(&[&store.disk_read_total, &store.disk_write_total]);
        self.net_card
            .chart
            .sync_from_rings(&[&store.net_rx_total, &store.net_tx_total]);
        self.bat_card.chart.sync_from_rings(&[&store.battery_watts]);
    }

    fn update_pills(&self) {
        let prof = *self.profile_state.borrow();
        if let Some(p) = prof {
            let (title, icon) = profile_display_info(Some(p.as_str()));
            self.pill_prof.icon.set_icon_name(Some(icon));
            self.pill_prof.label.set_text(title);
            self.pill_prof
                .btn
                .set_tooltip_text(Some(&format!("{title} profile — click to cycle mode")));
            self.pill_prof.set_visible(true);
        } else {
            self.pill_prof.set_visible(false);
        }

        let gpu = self.gpu_status.borrow();
        if let Some(ref gs) = *gpu {
            self.pill_gpu.label.set_text(gpu_mode_pill_label(gs.mode));
            self.pill_gpu.set_visible(true);
        } else {
            self.pill_gpu.set_visible(false);
        }
        drop(gpu);

        if let Some(lim) = self.charge_limit.get() {
            self.pill_bat
                .label
                .set_text(&format!("Charge limit {lim}%"));
            self.pill_bat.set_visible(true);
        } else {
            self.pill_bat.set_visible(false);
        }

        if let Some(ref snap) = self.last_snap {
            let cpu_t = snap.fans.cpu_temp_c.or(snap.cpu.temp_c);
            let cpu_r = snap
                .fans
                .cpu_fan_rpm
                .or_else(|| snap.fans.rpms.get("cpu_fan").copied())
                .or_else(|| snap.fans.rpms.values().next().copied());
            if cpu_t.is_some() || cpu_r.is_some() {
                let mut txt = self.fmt_temp_full(cpu_t);
                if let Some(r) = cpu_r {
                    txt.push_str(&format!(" · {r} rpm"));
                }
                self.pill_therm.label.set_text(&txt);
                self.pill_therm.set_visible(true);
            } else {
                self.pill_therm.set_visible(false);
            }
        }
    }

    fn sync_setup_card(&self) {
        if self.fake_mode || load_prefs().dismissed_setup {
            self.setup_card.set_visible(false);
            *self.setup_action.borrow_mut() = None;
            return;
        }
        let caps = self.last_caps.borrow();
        if let Some(ref map) = *caps {
            let hw_keys = [
                Capability::Profile,
                Capability::FanCurves,
                Capability::KbdRgb,
                Capability::KbdBrightness,
            ];
            let any_hw = hw_keys
                .iter()
                .any(|k| map.get(k).is_some_and(|s| s.available));
            if !any_hw {
                self.setup_icon
                    .set_icon_name(Some("dialog-information-symbolic"));
                self.setup_title
                    .set_text("ASUS hardware controls unavailable");
                self.setup_body.set_text(
                    "No ASUS firmware features responded (check that asusd is running if you are on a supported ASUS laptop). Monitoring, display, and updates still work normally.",
                );
                self.setup_btn.set_label("View support matrix");
                self.setup_btn.set_sensitive(true);
                *self.setup_action.borrow_mut() = Some(SetupAction::OpenAbout);
                self.setup_card.set_visible(true);
                return;
            }
        }
        let cap_labels: Vec<&str> = caps
            .as_ref()
            .map(|map| {
                [
                    (Capability::Profile, "power profiles"),
                    (Capability::FanCurves, "fan curves"),
                    (Capability::BatteryThreshold, "battery limit"),
                    (Capability::GpuMode, "GPU mode"),
                    (Capability::KbdBrightness, "keyboard brightness"),
                    (Capability::KbdRgb, "keyboard lighting"),
                ]
                .into_iter()
                .filter_map(|(k, name)| map.get(&k).filter(|s| s.available).map(|_| name))
                .collect()
            })
            .unwrap_or_default();
        drop(caps);

        let ds = self.last_daemon.borrow();
        if let Some(ref st) = *ds {
            if !st.running {
                self.setup_icon
                    .set_icon_name(Some("dialog-information-symbolic"));
                self.setup_title.set_text("Background service is stopped");
                let body = if cap_labels.is_empty() {
                    "Start the background service to enable automation rules, profile persistence, and keyboard software effects.".to_string()
                } else {
                    format!(
                        "Detected hardware support: {}. Start the background service to enable automation rules, profile persistence, and keyboard software effects.",
                        cap_labels.join(", ")
                    )
                };
                self.setup_body.set_text(&body);
                self.setup_btn.set_label("Start background service");
                self.setup_btn.set_sensitive(true);
                *self.setup_action.borrow_mut() = Some(SetupAction::StartDaemon);
                self.setup_card.set_visible(true);
                return;
            }
        }
        self.setup_card.set_visible(false);
        *self.setup_action.borrow_mut() = None;
    }

    fn render_telemetry(&mut self, snap: &TelemetrySnapshot) {
        // Header uptime caption
        let cap_txt = if snap.uptime_s > 0.0 {
            format!(
                "Live readings, last two minutes · up {}",
                fmt_duration(snap.uptime_s)
            )
        } else {
            "Live readings, last two minutes".to_string()
        };
        if self.caption_lbl.text() != cap_txt {
            self.caption_lbl.set_text(&cap_txt);
        }

        if let Some(lim) = snap.battery.charge_limit {
            if !self.toggling_bat.get() {
                self.charge_limit.set(Some(lim));
            }
        }

        let store_arc = self.ctx.hub.telemetry_store();
        let store_guard = store_arc.lock().ok();
        if let Some(ref store) = store_guard {
            self.sync_charts_with_store(store);
        }
        let latest_t = store_guard.as_ref().map(|s| s.latest_mono_t).unwrap_or(0.0);

        // 1. CPU
        self.cpu_card
            .set_value(&format!("{:.0}", snap.cpu.total_pct), "%");
        self.cpu_card
            .set_mini(0, &self.fmt_temp_num(snap.cpu.temp_c));
        self.cpu_card.set_mini(
            1,
            &snap
                .cpu
                .avg_mhz
                .map(|m| format!("{:.2}", m / 1000.0))
                .unwrap_or_else(|| "–".into()),
        );
        let n_threads = self
            .last_static
            .as_ref()
            .map(|s| s.cpu_cores_logical)
            .filter(|&n| n > 0)
            .unwrap_or(snap.cpu.per_core.len() as u32);
        let cpu_max = store_guard
            .as_ref()
            .and_then(|s| ring_window_stats(&s.cpu_total, latest_t, WINDOW_S))
            .map(|(_, hi)| hi);
        let mut cpu_foot = format!(
            "load {:.2} · {n_threads} thread{}",
            snap.cpu.load_1,
            if n_threads == 1 { "" } else { "s" }
        );
        if let Some(m) = cpu_max {
            cpu_foot.push_str(&format!(" · max {m:.0} %"));
        }
        if snap.cpu.throttle_active {
            cpu_foot.push_str(" · THROTTLING");
            self.cpu_card.set_badge(Some("Throttle"), "gold");
        } else if snap.cpu.throttle_events > 0 {
            let ev_txt = if snap.cpu.throttle_events >= 1_000 {
                format!("{:.1}k", snap.cpu.throttle_events as f64 / 1_000.0)
            } else {
                snap.cpu.throttle_events.to_string()
            };
            cpu_foot.push_str(&format!(" · {ev_txt} boost limits (since boot)"));
            self.cpu_card.set_badge(None, "");
        } else {
            self.cpu_card.set_badge(None, "");
        }
        self.cpu_card.box_.set_tooltip_text(Some(
            "Kernel boost ceiling events since boot indicate normal turbo power/thermal limit hits under load unless Throttle is currently active.",
        ));
        self.cpu_card.set_foot(&cpu_foot);

        // 2. Memory
        let total = snap.mem.total_bytes;
        let used = snap.mem.used_bytes;
        if total > 0 {
            let total_gib = (total as f64) / GIB;
            self.mem_card
                .chart
                .set_y_fixed(Some((0.0, total_gib.max(1.0))));
            self.mem_card.set_value(
                &format!("{:.1}", (used as f64) / GIB),
                &format!("GiB of {:.1}", total_gib),
            );
            let cache_tot = snap
                .mem
                .cached_bytes
                .saturating_add(snap.mem.buffers_bytes)
                .saturating_add(snap.mem.sreclaimable_bytes);
            self.mem_card.set_foot(&format!(
                "{:.0} % in use · cache {}",
                snap.mem.used_pct(),
                fmt_bytes(cache_tot)
            ));
        } else {
            self.mem_card.set_value("–", "GiB");
            self.mem_card.set_foot("");
        }
        self.mem_card.set_mini(
            0,
            &if snap.mem.swap_total_bytes > 0 {
                format!("{:.1}", (snap.mem.swap_used_bytes as f64) / GIB)
            } else {
                "off".into()
            },
        );
        self.mem_card.set_mini(
            1,
            &format!("{:.1}", (snap.mem.available_bytes as f64) / GIB),
        );

        // 3. dGPU
        self.render_dgpu_card(snap);

        // 4. iGPU
        if let Some(child) = self.igpu_card.box_.parent() {
            child.set_visible(snap.igpu.present || !snap.dgpu.present);
        }
        let ig_title = self
            .last_static
            .as_ref()
            .and_then(|s| s.igpu_name.as_deref())
            .or(snap.igpu.name.as_deref());
        let ig_fallback = gpu_vendor_title(ig_title, "Intel graphics");
        let ig_label = ig_title.unwrap_or(&ig_fallback).replace(" Graphics", "");
        self.igpu_card.title.set_text(&ig_label);
        self.igpu_card
            .title
            .set_tooltip_text(Some(ig_title.unwrap_or(&ig_fallback)));
        if snap.igpu.present {
            let util = snap.igpu.render_busy_pct.or(snap.igpu.awake_pct);
            self.igpu_card.set_value(
                &util
                    .map(|u| format!("{u:.0}"))
                    .unwrap_or_else(|| "–".into()),
                "%",
            );
            self.igpu_card.set_mini(
                0,
                &snap
                    .igpu
                    .act_mhz
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "–".into()),
            );
            self.igpu_card.set_mini(
                1,
                &snap
                    .igpu
                    .awake_pct
                    .map(|a| format!("{a:.0}"))
                    .unwrap_or_else(|| "–".into()),
            );
            let mut ig_foot = String::from("render engine busy");
            if let Some(req) = snap.igpu.req_mhz {
                ig_foot.push_str(&format!(" · requested {req} MHz"));
            }
            self.igpu_card.set_foot(&ig_foot);
        } else {
            self.igpu_card.set_value("–", "");
            self.igpu_card.set_mini(0, "–");
            self.igpu_card.set_mini(1, "–");
            self.igpu_card.set_foot("No integrated GPU detected.");
        }

        // 5 & 6. CPU Fan & GPU Fan
        let cpu_rpm = snap
            .fans
            .cpu_fan_rpm
            .or_else(|| snap.fans.rpms.get("cpu_fan").copied())
            .or_else(|| snap.fans.rpms.values().next().copied());
        let gpu_rpm = snap
            .fans
            .gpu_fan_rpm
            .or_else(|| snap.fans.rpms.get("gpu_fan").copied())
            .or_else(|| snap.fans.rpms.values().nth(1).copied());
        self.fan_cpu_card.set_mini(
            0,
            &self.fmt_temp_num(snap.fans.cpu_temp_c.or(snap.cpu.temp_c)),
        );
        let gpu_t_for_fan = if snap.dgpu.active {
            snap.fans.dgpu_temp_c.or(snap.dgpu.temp_c)
        } else {
            None
        };
        self.fan_gpu_card
            .set_mini(0, &self.fmt_temp_num(gpu_t_for_fan));

        self.fan_cpu_card.set_value(
            &cpu_rpm.map(|r| r.to_string()).unwrap_or_else(|| "–".into()),
            "rpm",
        );
        let cpu_fan_foot = store_guard
            .as_ref()
            .and_then(|s| ring_window_stats(&s.fan_cpu, latest_t, WINDOW_S))
            .map(|(lo, hi)| format!("min {lo:.0} · max {hi:.0} rpm"))
            .unwrap_or_else(|| "No fan sensor".into());
        self.fan_cpu_card.set_foot(&cpu_fan_foot);

        self.fan_gpu_card.set_value(
            &gpu_rpm.map(|r| r.to_string()).unwrap_or_else(|| "–".into()),
            "rpm",
        );
        let gpu_fan_foot = store_guard
            .as_ref()
            .and_then(|s| ring_window_stats(&s.fan_gpu, latest_t, WINDOW_S))
            .map(|(lo, hi)| format!("min {lo:.0} · max {hi:.0} rpm"))
            .unwrap_or_else(|| "No fan sensor".into());
        self.fan_gpu_card.set_foot(&gpu_fan_foot);

        // 7. Storage
        let tot_r: f64 = snap.disks.iter().map(|d| d.read_bps).sum();
        let tot_w: f64 = snap.disks.iter().map(|d| d.write_bps).sum();
        let (r_val, r_unit) = split_rate(tot_r);
        self.disk_card.set_value(&r_val, &r_unit);
        self.disk_card.set_mini(0, &fmt_rate_bps(tot_w));
        let main_disk = snap.disks.first();
        self.disk_card.set_mini(
            1,
            &self.fmt_temp_num(main_disk.and_then(|d| d.temp_c).or(snap.fans.nvme_temp_c)),
        );
        let disk_foot = match main_disk {
            Some(d) => format!("read · {} busy {:.0}%", d.name, d.busy_pct),
            None => "read · no disks".into(),
        };
        self.disk_card.set_foot(&disk_foot);

        // 8. Network
        let tot_rx: f64 = snap
            .net
            .iter()
            .filter(|n| !n.is_virtual)
            .map(|n| n.rx_bps)
            .sum();
        let tot_tx: f64 = snap
            .net
            .iter()
            .filter(|n| !n.is_virtual)
            .map(|n| n.tx_bps)
            .sum();
        let (rx_val, rx_unit) = split_rate(tot_rx);
        self.net_card.set_value(&rx_val, &rx_unit);
        self.net_card.set_mini(0, &fmt_rate_bps(tot_tx));
        let up_ifaces: Vec<&str> = snap
            .net
            .iter()
            .filter(|n| !n.is_virtual && n.link_up)
            .map(|n| n.iface.as_str())
            .collect();
        let net_foot = if up_ifaces.is_empty() {
            "down · no physical link up".to_string()
        } else {
            format!("down · {}", up_ifaces.join(", "))
        };
        self.net_card.set_foot(&net_foot);

        // 9. Battery
        if !snap.battery.present {
            self.bat_card.set_value("–", "");
            self.bat_card.set_mini(0, "–");
            self.bat_card.set_mini(1, "–");
            self.bat_card.set_badge(None, "");
            self.bat_card.set_foot("No battery");
        } else {
            self.bat_card.set_value(
                &snap
                    .battery
                    .power_w
                    .map(|w| format!("{w:.1}"))
                    .unwrap_or_else(|| "–".into()),
                "W",
            );
            self.bat_card.set_mini(
                0,
                &snap
                    .battery
                    .percent
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "–".into()),
            );
            self.bat_card.set_mini(
                1,
                &self
                    .battery_health_pct
                    .map(|h| format!("{h:.0}"))
                    .unwrap_or_else(|| "–".into()),
            );
            let st_raw = snap.battery.status.as_deref().unwrap_or("");
            let st_low = st_raw.to_ascii_lowercase();
            let foot = match st_low.as_str() {
                "discharging" => "draw from battery",
                "charging" => "charging rate",
                "full" | "fully-charged" => "full, on AC",
                "not charging" => "held at limit, on AC",
                _ => st_raw,
            };
            self.bat_card.set_foot(foot);
            if matches!(
                st_low.as_str(),
                "charging" | "full" | "fully-charged" | "not charging"
            ) {
                self.bat_card.set_badge(Some(st_raw), "gold");
            } else {
                self.bat_card.set_badge(None, "");
            }
        }

        drop(store_guard);
        self.update_pills();
        self.update_readiness();
    }

    fn update_readiness(&self) {
        let prof = *self.profile_state.borrow();
        let lim = self.charge_limit.get();
        let r = compute_readiness(
            self.last_snap.as_ref(),
            self.last_static.as_ref(),
            prof,
            lim,
            self.dgpu_culprit_count,
            self.updates_count,
            &self.temp_unit,
        );
        for cls in ["tone-ok", "tone-warn", "tone-err"] {
            self.readiness_card.remove_css_class(cls);
        }
        self.readiness_card
            .add_css_class(&format!("tone-{}", r.tone));
        set_pill_tone(&self.readiness_badge, r.badge, r.tone);
        if self.readiness_lbl.text() != r.line {
            self.readiness_lbl.set_text(&r.line);
        }
        if self.readiness_btn1.label().as_deref() != Some(r.primary_lbl) {
            self.readiness_btn1.set_label(r.primary_lbl);
        }
        self.readiness_target1.set(r.primary_target);
        if let (Some(lbl2), Some(tgt2)) = (r.secondary_lbl, r.secondary_target) {
            if self.readiness_btn2.label().as_deref() != Some(lbl2.as_str()) {
                self.readiness_btn2.set_label(&lbl2);
            }
            self.readiness_target2.set(Some(tgt2));
            self.readiness_btn2.set_visible(true);
        } else {
            self.readiness_target2.set(None);
            self.readiness_btn2.set_visible(false);
        }
    }

    fn render_dgpu_card(&self, snap: &TelemetrySnapshot) {
        let raw_name = snap
            .dgpu
            .name
            .as_deref()
            .or_else(|| {
                self.last_static
                    .as_ref()
                    .and_then(|s| s.dgpu_name.as_deref())
            })
            .unwrap_or("NVIDIA graphics");
        let short_name = raw_name
            .replace("NVIDIA GeForce ", "GeForce ")
            .replace(" Laptop GPU", "");
        self.dgpu_card.title.set_text(&short_name);
        self.dgpu_card.title.set_tooltip_text(Some(raw_name));

        let rt = snap.dgpu.runtime_status.as_deref().unwrap_or("");
        let sl = snap.dgpu.state_label.as_deref().unwrap_or("");
        if sl == "lost" || rt == "error" {
            self.dgpu_card.set_value("Unavailable", "");
            self.dgpu_card
                .set_foot("driver lost the GPU · restart usually recovers it");
            self.dgpu_card.set_badge(Some("Error"), "gold");
            self.dgpu_card.set_mini(0, "–");
            self.dgpu_card.set_mini(1, "–");
            return;
        }
        if !snap.dgpu.present {
            self.dgpu_card.set_value("–", "");
            self.dgpu_card.set_foot(&format!(
                "No readings from {}. Check the driver, then reopen this page.",
                gpu_vendor_title(Some(raw_name), "NVIDIA graphics")
            ));
            self.dgpu_card.set_badge(None, "");
            self.dgpu_card.set_mini(0, "–");
            self.dgpu_card.set_mini(1, "–");
            return;
        }
        if !snap.dgpu.active || sl == "suspended" || sl == "sleeping" || sl == "idle-released" {
            let idle_rel = sl == "idle-released";
            self.dgpu_card
                .set_value(if idle_rel { "Idle" } else { "Sleeping" }, "");
            let pstate = snap.dgpu.power_state.as_deref().unwrap_or("D3");
            self.dgpu_card.set_foot(if idle_rel {
                "idle: polling paused so it can sleep"
            } else {
                "suspended cleanly, not polled so it stays asleep"
            });
            self.dgpu_card
                .set_badge(Some(if idle_rel { "Idle" } else { pstate }), "");
            if idle_rel {
                self.dgpu_card
                    .set_mini(0, &self.fmt_temp_num(snap.dgpu.temp_c));
                self.dgpu_card.set_mini(
                    1,
                    &snap
                        .dgpu
                        .power_w
                        .map(|w| format!("{w:.1}"))
                        .unwrap_or_else(|| "–".into()),
                );
            } else {
                self.dgpu_card.set_mini(0, "–");
                self.dgpu_card.set_mini(1, "–");
            }
            return;
        }

        self.dgpu_card.set_value(
            &snap
                .dgpu
                .util_pct
                .map(|u| format!("{u:.0}"))
                .unwrap_or_else(|| "–".into()),
            "%",
        );
        self.dgpu_card
            .set_mini(0, &self.fmt_temp_num(snap.dgpu.temp_c));
        self.dgpu_card.set_mini(
            1,
            &snap
                .dgpu
                .power_w
                .map(|w| format!("{w:.1}"))
                .unwrap_or_else(|| "–".into()),
        );
        let badge = snap
            .dgpu
            .pstate
            .map(|p| format!("P{p}"))
            .unwrap_or_else(|| "Awake".into());
        self.dgpu_card.set_badge(Some(&badge), "gold");
        let foot = match (snap.dgpu.vram_used_bytes, snap.dgpu.vram_total_bytes) {
            (Some(u), Some(t)) => format!("VRAM {} of {}", fmt_bytes(u), fmt_bytes(t)),
            _ => "Awake, but the VRAM reading did not come through.".into(),
        };
        self.dgpu_card.set_foot(&foot);
    }
}

impl PageWidget for DashboardPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn can_park(&self) -> bool {
        false
    }

    fn on_shown(&mut self) {
        self.sync_charts_from_store();
        self.ctx.hub.send(GuiCommand::FetchGpuStatus);
        self.ctx.hub.send(GuiCommand::FetchCapabilities);
        self.ctx.hub.send(GuiCommand::FetchBatteryAnalytics);
        if self
            .last_snap
            .as_ref()
            .is_some_and(|s| s.dgpu.runtime_status.as_deref() == Some("active"))
        {
            self.ctx.hub.send(GuiCommand::FetchDgpuCulprits);
        }
        self.sync_setup_card();
        self.update_pills();
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        self.last_static = Some(info.clone());
        if let Some(ref snap) = self.last_snap.clone() {
            self.render_telemetry(snap);
        }
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, temp_unit: &str) {
        if self.temp_unit != temp_unit {
            self.temp_unit = temp_unit.to_string();
            self.sync_temp_labels();
        }
        let dgpu_awake = snap.dgpu.present
            && (snap.dgpu.runtime_status.as_deref() == Some("active")
                || snap.dgpu.state_label.as_deref() == Some("awake"));
        if dgpu_awake {
            if !self.dgpu_culprits_requested && self.dgpu_culprit_count.is_none() {
                self.dgpu_culprits_requested = true;
                self.ctx.hub.send(GuiCommand::FetchDgpuCulprits);
            }
        } else {
            self.dgpu_culprits_requested = false;
            self.dgpu_culprit_count = None;
        }
        self.last_snap = Some(snap.clone());
        self.render_telemetry(snap);
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        *self.last_daemon.borrow_mut() = Some(status.clone());
        if let Some(ref p_str) = status.profile {
            if let Ok(parsed) = Profile::parse(p_str) {
                *self.profile_state.borrow_mut() = Some(parsed);
            }
        }
        if let Some(thr) = status.battery_threshold {
            if !self.toggling_bat.get() {
                self.charge_limit.set(Some(thr));
            }
        }
        self.update_pills();
        self.update_readiness();
        self.sync_setup_card();
    }

    fn on_breakpoint(&mut self, level: u8) {
        let narrow = level >= 2;
        self.readiness_card.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.readiness_btns.set_halign(if narrow {
            gtk4::Align::Start
        } else {
            gtk4::Align::End
        });
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::GpuStatusLoaded(Ok(gs)) => {
                *self.gpu_status.borrow_mut() = Some(gs.clone());
                self.update_pills();
            }
            GuiEvent::CapabilitiesLoaded { caps, .. } => {
                *self.last_caps.borrow_mut() = Some(caps.clone());
                self.sync_setup_card();
            }
            GuiEvent::BatteryAnalyticsLoaded { health, .. } => {
                self.battery_health_pct = health.health_pct;
                if let Some(ref snap) = self.last_snap.clone() {
                    self.render_telemetry(snap);
                }
            }
            GuiEvent::UpdatesChecked(Ok(rep)) => {
                self.updates_count = Some(rep.update_count());
                self.update_readiness();
            }
            GuiEvent::DgpuCulpritsLoaded(rep) => {
                self.dgpu_culprit_count = if rep.dgpu_active {
                    Some(rep.culprits.len())
                } else {
                    Some(0)
                };
                self.update_readiness();
            }
            GuiEvent::ActionOk(_) | GuiEvent::ActionErr(_) => {
                self.toggling_bat.set(false);
                self.setup_btn.set_sensitive(true);
            }
            GuiEvent::IpcPush(ipc) => {
                if let Some(p_str) = ipc.data.get("profile").and_then(|v| v.as_str()) {
                    if let Ok(parsed) = Profile::parse(p_str) {
                        *self.profile_state.borrow_mut() = Some(parsed);
                        self.update_pills();
                    }
                }
            }
            _ => {}
        }
    }

    fn on_temp_unit_changed(&mut self, unit: &str) {
        self.temp_unit = unit.to_string();
        self.sync_temp_labels();
        if let Some(ref snap) = self.last_snap.clone() {
            self.render_telemetry(snap);
        }
    }

    fn on_refresh(&mut self) {
        self.on_shown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_reports_calm_protected_sleeping_state() {
        let mut snap = TelemetrySnapshot::default();
        snap.cpu.temp_c = Some(48.0);
        snap.battery.present = true;
        snap.battery.percent = Some(75);
        snap.battery.charge_limit = Some(75);
        snap.dgpu.present = true;
        snap.dgpu.name = Some("NVIDIA GeForce RTX 5050 Laptop GPU".into());
        snap.dgpu.runtime_status = Some("suspended".into());

        let r = compute_readiness(
            Some(&snap),
            None,
            Some(Profile::Balanced),
            Some(75),
            None,
            Some(2),
            "C",
        );
        assert_eq!(r.badge, "Ready");
        assert_eq!(r.tone, "ok");
        assert!(r.line.contains("Balanced mode"));
        assert!(r.line.contains("Cool (48 °C)"));
        assert!(r.line.contains("Battery protected at 75%"));
        assert!(r.line.contains("RTX 5050 sleeping"));
        assert_eq!(r.secondary_lbl.as_deref(), Some("2 updates"));
    }

    #[test]
    fn readiness_flags_dgpu_awake_on_battery_and_hot_thermal() {
        let mut snap = TelemetrySnapshot::default();
        snap.cpu.temp_c = Some(91.0);
        snap.cpu.throttle_active = true;
        snap.battery.present = true;
        snap.battery.percent = Some(50);
        snap.battery.status = Some("Discharging".into());
        snap.dgpu.present = true;
        snap.dgpu.runtime_status = Some("active".into());

        let r = compute_readiness(
            Some(&snap),
            None,
            Some(Profile::Performance),
            Some(100),
            Some(3),
            None,
            "C",
        );
        assert_eq!(r.badge, "Hot / Alert");
        assert_eq!(r.tone, "err");
        assert!(r.line.contains("3 apps"));
        assert_eq!(r.primary_target, ReadinessTarget::Gpu);
    }
}
