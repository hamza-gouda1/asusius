// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Overview / Dashboard page (`can_park = false`) at 100% parity with `f532e93:dashboard.py`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use asusius_core::models::{CapStatus, Capability, GpuMode, GpuStatus, Profile};
use asusius_core::quirks::DmiInfo;
use asusius_sys::sampler::{StaticSystemInfo, TelemetrySnapshot};
use asusius_sys::services::ServiceAction;
use gtk4::glib;
use gtk4::prelude::*;

use crate::chartmath::SeriesRing;
use crate::charts::{
    Chart, ChartConfig, ChartEmptyState, ChartSeriesSpec, MemoryAllocationRack, MemoryRackSample,
};
use crate::pages::{action_button, hero_header, monitor_scroll_page, set_pill_tone, PageContext};
use crate::prefs::{load_prefs, save_prefs};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent, SharedTelemetryStore};
use crate::shell::PageWidget;
use crate::viewmodels::{
    fmt_bytes, fmt_duration, fmt_rate_bps, fmt_rpm, fmt_watts, gpu_vendor_title,
    profile_display_info, temp_value,
};
use crate::widgets::{PowerMood, PowerMoodGauge};

const WINDOW_S: f64 = 60.0;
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

enum MetricVisual {
    Sparkline(Chart),
    MemoryRack(MemoryAllocationRack),
}

struct MetricCard {
    box_: gtk4::Box,
    row: gtk4::Box,
    title: gtk4::Label,
    badge: gtk4::Label,
    value: gtk4::Label,
    unit: gtk4::Label,
    extra: gtk4::Box,
    visual: MetricVisual,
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
        Self::with_visual(
            title_txt,
            icon_name,
            MetricVisual::Sparkline(Chart::sparkline(cfg, series, 38)),
        )
    }

    fn new_memory_rack(title_txt: &str, icon_name: &str) -> Self {
        Self::with_visual(
            title_txt,
            icon_name,
            MetricVisual::MemoryRack(MemoryAllocationRack::new(38)),
        )
    }

    fn with_visual(title_txt: &str, icon_name: &str, visual: MetricVisual) -> Self {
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
        let val_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let value = gtk4::Label::new(Some("–"));
        value.add_css_class("stat-value");
        value.set_xalign(0.0);
        let unit = gtk4::Label::new(None);
        unit.add_css_class("stat-unit");
        unit.set_valign(gtk4::Align::End);
        unit.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        unit.set_visible(false);
        val_row.append(&value);
        val_row.append(&unit);
        let extra = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        extra.set_halign(gtk4::Align::End);
        extra.set_hexpand(true);
        extra.set_valign(gtk4::Align::End);
        row.append(&val_row);
        row.append(&extra);
        box_.append(&row);

        let vis_w: &gtk4::DrawingArea = match &visual {
            MetricVisual::Sparkline(c) => c.widget(),
            MetricVisual::MemoryRack(r) => r.widget(),
        };
        vis_w.set_margin_top(8);
        box_.append(vis_w);

        let foot = gtk4::Label::new(None);
        foot.add_css_class("stat-sub");
        foot.add_css_class("numeric");
        foot.set_xalign(0.0);
        foot.set_wrap(true);
        foot.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        foot.set_max_width_chars(30);
        foot.set_margin_top(6);
        box_.append(&foot);

        Self {
            box_,
            row,
            title,
            badge,
            value,
            unit,
            extra,
            visual,
            foot,
            minis: Vec::new(),
        }
    }

    fn chart(&self) -> Option<&Chart> {
        match &self.visual {
            MetricVisual::Sparkline(c) => Some(c),
            MetricVisual::MemoryRack(_) => None,
        }
    }

    fn set_chart_formatter(&self, f: impl Fn(f64) -> String + 'static) {
        if let MetricVisual::Sparkline(c) = &self.visual {
            c.set_formatter(f);
        }
    }

    fn set_memory_rack(&self, sample: MemoryRackSample) {
        if let MetricVisual::MemoryRack(r) = &self.visual {
            r.set_sample(sample);
        }
    }

    fn set_compact(&self, compact: bool) {
        if compact {
            self.row.set_orientation(gtk4::Orientation::Vertical);
            self.extra.set_halign(gtk4::Align::Start);
            self.extra.set_hexpand(false);
            self.extra.set_spacing(10);
        } else {
            self.row.set_orientation(gtk4::Orientation::Horizontal);
            self.extra.set_halign(gtk4::Align::End);
            self.extra.set_hexpand(true);
            self.extra.set_spacing(12);
        }
    }

    fn add_mini(&mut self, caption: &str, tooltip: &str) -> usize {
        let bx = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let val = gtk4::Label::new(Some("–"));
        val.add_css_class("mini-value");
        val.add_css_class("numeric");
        val.set_xalign(1.0);
        val.set_ellipsize(gtk4::pango::EllipsizeMode::End);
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

struct QuickBatPill {
    btn: gtk4::Button,
    icon: gtk4::Image,
    label: gtk4::Label,
    hint: gtk4::Label,
}

impl QuickBatPill {
    fn set_visible(&self, vis: bool) {
        if let Some(child) = self.btn.parent() {
            child.set_visible(vis);
        } else {
            self.btn.set_visible(vis);
        }
    }
}

fn clean_model_heading(dmi: &DmiInfo) -> String {
    let raw = if !dmi.product_family.trim().is_empty() {
        dmi.product_family.trim()
    } else {
        dmi.product_name.trim()
    };
    let clean = raw.split('_').next().unwrap_or(raw).trim();
    if clean.is_empty() {
        "Dashboard".to_string()
    } else {
        clean.to_string()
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

fn make_bat_oneshot_pill(flow: &gtk4::FlowBox) -> QuickBatPill {
    let btn = gtk4::Button::new();
    btn.add_css_class("quick-pill");
    btn.set_focus_on_click(false);
    btn.set_tooltip_text(Some("Click to charge to 100% once"));
    let inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let icon = gtk4::Image::from_icon_name("battery-level-80-symbolic");
    let label = gtk4::Label::new(Some("Limit"));
    label.add_css_class("numeric");
    let hint = gtk4::Label::new(Some("100% once"));
    hint.add_css_class("pill-inline-hint");
    hint.add_css_class("numeric");
    hint.set_valign(gtk4::Align::Center);
    inner.append(&icon);
    inner.append(&label);
    inner.append(&hint);
    btn.set_child(Some(&inner));
    flow.insert(&btn, -1);
    if let Some(parent) = btn.parent() {
        parent.set_focusable(false);
    }
    QuickBatPill {
        btn,
        icon,
        label,
        hint,
    }
}

fn format_hero_util(pct: Option<f64>) -> String {
    match pct {
        Some(v) if v.is_finite() => format!("{:.0}%", v.clamp(0.0, 100.0) + 0.0),
        _ => "–".into(),
    }
}

fn format_hero_clock_ghz(mhz: Option<f64>) -> String {
    match mhz {
        Some(v) if v.is_finite() && v >= 0.0 => format!("{:.2}", v / 1000.0),
        _ => "–".into(),
    }
}

fn format_hero_bat_pill(
    limit: Option<i64>,
    one_shot_base: Option<i64>,
) -> Option<(String, Option<&'static str>, bool)> {
    if let Some(base) = one_shot_base {
        Some((format!("100% once (→ {base}%)"), Some("Cancel"), true))
    } else {
        let lim = limit?;
        if lim < 100 {
            Some((format!("Limit {lim}%"), Some("100% once"), false))
        } else {
            Some(("Limit 100%".into(), None, false))
        }
    }
}

fn format_hero_cpu_meta(cpu_rpm: Option<u32>) -> String {
    fmt_rpm(cpu_rpm)
}

fn format_hero_dgpu_meta(gpu_rpm: Option<u32>, power_w: Option<f64>) -> String {
    format!("{} · {}", fmt_rpm(gpu_rpm), fmt_watts(power_w))
}

fn set_label_if_changed(lbl: &gtk4::Label, next: &str) {
    if lbl.text() != next {
        lbl.set_text(next);
    }
}

fn ring_window_stats(ring: &SeriesRing, latest_t: f64, window_s: f64) -> Option<(f64, f64)> {
    ring.min_max_since(Some(latest_t - window_s))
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
        ..ChartConfig::default()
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
        GpuMode::Smart => "Smart graphics",
        GpuMode::Manual => "Manual graphics",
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
    title_lbl: gtk4::Label,
    caption_lbl: gtk4::Label,
    pills_flow: gtk4::FlowBox,
    pill_prof: QuickPill,
    pill_gpu: QuickPill,
    pill_bat: QuickBatPill,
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
    hero_therm_win: gtk4::Label,
    hero_therm_cols: gtk4::Box,
    hero_therm_sep: gtk4::Separator,
    hero_cpu_throttle_badge: gtk4::Label,
    hero_cpu_val: gtk4::Label,
    hero_cpu_minis: gtk4::Box,
    hero_cpu_temp: gtk4::Label,
    hero_cpu_temp_cap: gtk4::Label,
    hero_cpu_ghz: gtk4::Label,
    hero_cpu_chart: Chart,
    hero_cpu_meta: gtk4::Label,
    hero_cpu_foot: gtk4::Label,
    hero_dgpu_name: gtk4::Label,
    hero_dgpu_badge: gtk4::Label,
    hero_dgpu_meta: gtk4::Label,
    hero_dgpu_val: gtk4::Label,
    hero_dgpu_minis: gtk4::Box,
    hero_dgpu_temp: gtk4::Label,
    hero_dgpu_temp_cap: gtk4::Label,
    hero_dgpu_ghz: gtk4::Label,
    hero_dgpu_status_sub: gtk4::Label,
    hero_dgpu_chart: Chart,
    hero_dgpu_foot: gtk4::Label,
    cards_top: gtk4::FlowBox,
    cards_bot: gtk4::FlowBox,
    preset_bar: gtk4::Box,
    presets_flow: gtk4::FlowBox,
    preset_btns: Vec<(&'static str, gtk4::Button)>,
    active_scenario: Option<String>,
    dgpu_culprit_count: Option<usize>,
    dgpu_culprits_requested: bool,
    updates_count: Option<usize>,
    mem_card: MetricCard,
    igpu_card: MetricCard,
    disk_card: MetricCard,
    net_card: MetricCard,
    bat_card: MetricCard,
    profile_state: Rc<RefCell<Option<Profile>>>,
    gpu_status: Rc<RefCell<Option<GpuStatus>>>,
    charge_limit: Rc<Cell<Option<i64>>>,
    one_shot_base_limit: Rc<Cell<Option<i64>>>,
    toggling_bat: Rc<Cell<bool>>,
    last_caps: Rc<RefCell<Option<BTreeMap<Capability, CapStatus>>>>,
    last_daemon: Rc<RefCell<Option<DaemonStatus>>>,
    last_static: Option<StaticSystemInfo>,
    last_snap: Option<TelemetrySnapshot>,
    battery_health_pct: Option<f64>,
    temp_unit: String,
    fake_mode: bool,
    dismissed_setup: Rc<std::cell::Cell<bool>>,
}

impl DashboardPage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 14);
        let fake_mode = std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
            || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some();

        let (hdr, title_lbl, caption_lbl, _pills_hdr) = hero_header("Dashboard", "Live readings");
        root_box.append(&hdr);

        // Actionable-only readiness banner (hidden while healthy/ok)
        let readiness_card = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        readiness_card.add_css_class("readiness-card");
        readiness_card.add_css_class("tone-ok");
        readiness_card.set_valign(gtk4::Align::Center);
        readiness_card.set_visible(false);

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

        // Quick-control pills (explicit menu for battery charge limit)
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

        let pill_bat = make_bat_oneshot_pill(&pills_flow);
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

        // Dismissible .setup-card onboarding/service banner (hidden when healthy)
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

        // Hero CPU & GPU card (utilization-first, live temp + clock, clickable halves)
        let hero_therm = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        hero_therm.add_css_class("tile");
        hero_therm.add_css_class("monitor-panel");

        let hero_therm_hdr = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        let hero_therm_title = gtk4::Label::new(Some("CPU & GPU"));
        hero_therm_title.add_css_class("panel-title");
        hero_therm_title.set_xalign(0.0);
        let hero_therm_win = gtk4::Label::new(Some("Utilization · last 60 seconds"));
        hero_therm_win.add_css_class("stat-caption");
        hero_therm_win.set_valign(gtk4::Align::Center);
        hero_therm_win.set_hexpand(true);
        hero_therm_win.set_xalign(0.0);
        let hero_fans_btn = action_button("Fan curves", "flat", None);
        let nav_hero_fans = Rc::clone(&ctx.navigate);
        hero_fans_btn.connect_clicked(move |_| nav_hero_fans("fans"));
        hero_therm_hdr.append(&hero_therm_title);
        hero_therm_hdr.append(&hero_therm_win);
        hero_therm_hdr.append(&hero_fans_btn);
        hero_therm.append(&hero_therm_hdr);

        let hero_therm_cols = gtk4::Box::new(gtk4::Orientation::Horizontal, 16);
        hero_therm_cols.set_homogeneous(false);

        let cpu_col = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        let cpu_head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let cpu_col_lbl = gtk4::Label::new(Some("CPU"));
        cpu_col_lbl.add_css_class("tile-title");
        cpu_col_lbl.set_xalign(0.0);
        let hero_cpu_throttle_badge = gtk4::Label::new(Some("Throttle"));
        hero_cpu_throttle_badge.add_css_class("pill");
        hero_cpu_throttle_badge.add_css_class("gold");
        hero_cpu_throttle_badge.set_valign(gtk4::Align::Center);
        hero_cpu_throttle_badge.set_visible(false);
        let cpu_head_spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        cpu_head_spacer.set_hexpand(true);
        let hero_cpu_meta = gtk4::Label::new(Some("–"));
        hero_cpu_meta.add_css_class("stat-sub");
        hero_cpu_meta.add_css_class("mono-num");
        hero_cpu_meta.set_xalign(1.0);
        hero_cpu_meta.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let cpu_go = gtk4::Image::from_icon_name("go-next-symbolic");
        cpu_go.add_css_class("card-go");
        cpu_head.append(&cpu_col_lbl);
        cpu_head.append(&hero_cpu_throttle_badge);
        cpu_head.append(&cpu_head_spacer);
        cpu_head.append(&hero_cpu_meta);
        cpu_head.append(&cpu_go);

        let cpu_val_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let hero_cpu_val = gtk4::Label::new(Some("–"));
        hero_cpu_val.add_css_class("hero-temp-val");
        hero_cpu_val.set_xalign(0.0);

        let hero_cpu_minis = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
        hero_cpu_minis.set_halign(gtk4::Align::End);
        hero_cpu_minis.set_valign(gtk4::Align::End);
        hero_cpu_minis.set_hexpand(true);
        hero_cpu_minis.set_margin_bottom(4);

        let hero_cpu_temp_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let hero_cpu_temp = gtk4::Label::new(Some("–"));
        hero_cpu_temp.add_css_class("mini-value");
        hero_cpu_temp.add_css_class("numeric");
        hero_cpu_temp.set_xalign(1.0);
        let hero_cpu_temp_cap = gtk4::Label::new(Some("°C pkg"));
        hero_cpu_temp_cap.add_css_class("mini-label");
        hero_cpu_temp_cap.set_xalign(1.0);
        hero_cpu_temp_box.append(&hero_cpu_temp);
        hero_cpu_temp_box.append(&hero_cpu_temp_cap);

        let hero_cpu_ghz_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let hero_cpu_ghz = gtk4::Label::new(Some("–"));
        hero_cpu_ghz.add_css_class("mini-value");
        hero_cpu_ghz.add_css_class("numeric");
        hero_cpu_ghz.set_xalign(1.0);
        let hero_cpu_ghz_cap = gtk4::Label::new(Some("GHz avg"));
        hero_cpu_ghz_cap.add_css_class("mini-label");
        hero_cpu_ghz_cap.set_xalign(1.0);
        hero_cpu_ghz_box.append(&hero_cpu_ghz);
        hero_cpu_ghz_box.append(&hero_cpu_ghz_cap);

        hero_cpu_minis.append(&hero_cpu_temp_box);
        hero_cpu_minis.append(&hero_cpu_ghz_box);
        cpu_val_row.append(&hero_cpu_val);
        cpu_val_row.append(&hero_cpu_minis);

        let hero_cpu_chart = Chart::sparkline(
            compact_cfg(Some((0.0, 100.0)), Some(0.0), 10.0),
            vec![ChartSeriesSpec::new("CPU", "primary", true, false)],
            44,
        );
        hero_cpu_chart.set_formatter(|v| format!("{v:.0}%"));
        let hero_cpu_foot = gtk4::Label::new(Some("–"));
        hero_cpu_foot.add_css_class("stat-sub");
        hero_cpu_foot.add_css_class("numeric");
        hero_cpu_foot.set_xalign(0.0);
        hero_cpu_foot.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        cpu_col.append(&cpu_head);
        cpu_col.append(&cpu_val_row);
        cpu_col.append(hero_cpu_chart.widget());
        cpu_col.append(&hero_cpu_foot);

        let hero_cpu_btn = gtk4::Button::new();
        hero_cpu_btn.add_css_class("flat");
        hero_cpu_btn.add_css_class("hero-half-btn");
        hero_cpu_btn.set_hexpand(true);
        hero_cpu_btn.set_focus_on_click(false);
        hero_cpu_btn.set_tooltip_text(Some("Open Processor monitor"));
        hero_cpu_btn.set_child(Some(&cpu_col));
        let nav_hero_cpu = Rc::clone(&ctx.navigate);
        hero_cpu_btn.connect_clicked(move |_| nav_hero_cpu("cpu"));

        let hero_therm_sep = gtk4::Separator::new(gtk4::Orientation::Vertical);
        hero_therm_sep.add_css_class("hero-therm-sep");

        let dgpu_col = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        let dgpu_head = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let hero_dgpu_name = gtk4::Label::new(Some("NVIDIA graphics"));
        hero_dgpu_name.add_css_class("tile-title");
        hero_dgpu_name.set_xalign(0.0);
        hero_dgpu_name.set_hexpand(true);
        hero_dgpu_name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let hero_dgpu_meta = gtk4::Label::new(None);
        hero_dgpu_meta.add_css_class("stat-sub");
        hero_dgpu_meta.add_css_class("mono-num");
        hero_dgpu_meta.set_xalign(1.0);
        hero_dgpu_meta.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        hero_dgpu_meta.set_visible(false);
        let hero_dgpu_badge = gtk4::Label::new(None);
        hero_dgpu_badge.add_css_class("pill");
        hero_dgpu_badge.set_valign(gtk4::Align::Center);
        hero_dgpu_badge.set_visible(false);
        let dgpu_go = gtk4::Image::from_icon_name("go-next-symbolic");
        dgpu_go.add_css_class("card-go");
        dgpu_head.append(&hero_dgpu_name);
        dgpu_head.append(&hero_dgpu_meta);
        dgpu_head.append(&hero_dgpu_badge);
        dgpu_head.append(&dgpu_go);

        let dgpu_val_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let hero_dgpu_val = gtk4::Label::new(Some("–"));
        hero_dgpu_val.add_css_class("hero-temp-val");
        hero_dgpu_val.set_xalign(0.0);

        let dgpu_extra = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
        dgpu_extra.set_halign(gtk4::Align::End);
        dgpu_extra.set_valign(gtk4::Align::End);
        dgpu_extra.set_hexpand(true);
        dgpu_extra.set_margin_bottom(4);

        let hero_dgpu_minis = gtk4::Box::new(gtk4::Orientation::Horizontal, 14);
        hero_dgpu_minis.set_visible(false);

        let hero_dgpu_temp_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let hero_dgpu_temp = gtk4::Label::new(Some("–"));
        hero_dgpu_temp.add_css_class("mini-value");
        hero_dgpu_temp.add_css_class("numeric");
        hero_dgpu_temp.set_xalign(1.0);
        let hero_dgpu_temp_cap = gtk4::Label::new(Some("°C gpu"));
        hero_dgpu_temp_cap.add_css_class("mini-label");
        hero_dgpu_temp_cap.set_xalign(1.0);
        hero_dgpu_temp_box.append(&hero_dgpu_temp);
        hero_dgpu_temp_box.append(&hero_dgpu_temp_cap);

        let hero_dgpu_ghz_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let hero_dgpu_ghz = gtk4::Label::new(Some("–"));
        hero_dgpu_ghz.add_css_class("mini-value");
        hero_dgpu_ghz.add_css_class("numeric");
        hero_dgpu_ghz.set_xalign(1.0);
        let hero_dgpu_ghz_cap = gtk4::Label::new(Some("GHz core"));
        hero_dgpu_ghz_cap.add_css_class("mini-label");
        hero_dgpu_ghz_cap.set_xalign(1.0);
        hero_dgpu_ghz_box.append(&hero_dgpu_ghz);
        hero_dgpu_ghz_box.append(&hero_dgpu_ghz_cap);

        hero_dgpu_minis.append(&hero_dgpu_temp_box);
        hero_dgpu_minis.append(&hero_dgpu_ghz_box);

        let hero_dgpu_status_sub = gtk4::Label::new(Some("–"));
        hero_dgpu_status_sub.add_css_class("stat-sub");
        hero_dgpu_status_sub.add_css_class("mono-num");
        hero_dgpu_status_sub.set_xalign(1.0);

        dgpu_extra.append(&hero_dgpu_minis);
        dgpu_extra.append(&hero_dgpu_status_sub);
        dgpu_val_row.append(&hero_dgpu_val);
        dgpu_val_row.append(&dgpu_extra);

        let hero_dgpu_chart = Chart::sparkline(
            compact_cfg(Some((0.0, 100.0)), Some(0.0), 10.0),
            vec![ChartSeriesSpec::new("GPU", "gold", true, false)],
            44,
        );
        hero_dgpu_chart.set_formatter(|v| format!("{v:.0}%"));
        let hero_dgpu_foot = gtk4::Label::new(Some("–"));
        hero_dgpu_foot.add_css_class("stat-sub");
        hero_dgpu_foot.add_css_class("numeric");
        hero_dgpu_foot.set_xalign(0.0);
        hero_dgpu_foot.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        dgpu_col.append(&dgpu_head);
        dgpu_col.append(&dgpu_val_row);
        dgpu_col.append(hero_dgpu_chart.widget());
        dgpu_col.append(&hero_dgpu_foot);

        let hero_dgpu_btn = gtk4::Button::new();
        hero_dgpu_btn.add_css_class("flat");
        hero_dgpu_btn.add_css_class("hero-half-btn");
        hero_dgpu_btn.set_hexpand(true);
        hero_dgpu_btn.set_focus_on_click(false);
        hero_dgpu_btn.set_tooltip_text(Some("Open NVIDIA graphics monitor"));
        hero_dgpu_btn.set_child(Some(&dgpu_col));
        let nav_hero_dgpu = Rc::clone(&ctx.navigate);
        hero_dgpu_btn.connect_clicked(move |_| nav_hero_dgpu("dgpu"));

        hero_therm_cols.append(&hero_cpu_btn);
        hero_therm_cols.append(&hero_therm_sep);
        hero_therm_cols.append(&hero_dgpu_btn);
        hero_therm.append(&hero_therm_cols);
        root_box.append(&hero_therm);

        // 5 compact secondary MetricCards in symmetric 3 + 2 rows (CPU lives in hero above)
        let mut mem_card = MetricCard::new_memory_rack("Memory", "asusius-memory-symbolic");
        mem_card.add_mini("GiB swap", "Swap used");
        mem_card.add_mini("GiB avail", "Available memory");

        let mut igpu_card = MetricCard::new(
            "Intel graphics",
            "asusius-igpu-symbolic",
            compact_cfg(Some((0.0, 100.0)), Some(0.0), 10.0),
            vec![ChartSeriesSpec::new("iGPU", "primary", true, false)],
        );
        igpu_card.set_chart_formatter(|v| format!("{v:.0}%"));
        igpu_card.add_mini("MHz", "GPU frequency");
        igpu_card.add_mini("% awake", "GPU awake share");

        let mut disk_card = MetricCard::new(
            "Storage",
            "drive-harddisk-solidstate-symbolic",
            compact_cfg(None, Some(0.0), 1_000_000.0),
            vec![
                ChartSeriesSpec::new("read", "primary", true, false),
                ChartSeriesSpec::new("write", "gold", false, false),
            ],
        );
        disk_card.set_chart_formatter(fmt_rate_bps);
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
        net_card.set_chart_formatter(fmt_rate_bps);
        net_card.add_mini("up", "Network upload rate");

        let mut bat_card = MetricCard::new(
            "Battery",
            "battery-level-80-symbolic",
            compact_cfg(None, Some(0.0), 60.0),
            vec![ChartSeriesSpec::new("Power", "primary", true, false)],
        );
        bat_card.set_chart_formatter(|v| {
            if (v - v.round()).abs() < 0.05 {
                format!("{v:.0} W")
            } else {
                format!("{v:.1} W")
            }
        });
        bat_card.add_mini("% charge", "Battery charge");
        bat_card.add_mini("% health", "Battery health");

        let cards_wrap = gtk4::Box::new(gtk4::Orientation::Vertical, 14);

        let cards_top = gtk4::FlowBox::new();
        cards_top.set_selection_mode(gtk4::SelectionMode::None);
        cards_top.set_homogeneous(true);
        cards_top.set_max_children_per_line(3);
        cards_top.set_min_children_per_line(1);
        cards_top.set_column_spacing(14);
        cards_top.set_row_spacing(14);
        cards_top.set_activate_on_single_click(true);

        let top_keys: [&'static str; 3] = ["memory", "igpu", "battery"];
        for card in [&mem_card, &igpu_card, &bat_card] {
            cards_top.insert(&card.box_, -1);
            if let Some(child) = card.box_.parent() {
                child.add_css_class("card-child");
            }
        }
        let nav_top = Rc::clone(&ctx.navigate);
        cards_top.connect_child_activated(move |_, ch| {
            let idx = ch.index();
            if idx >= 0 {
                if let Some(&key) = top_keys.get(idx as usize) {
                    nav_top(key);
                }
            }
        });

        let cards_bot = gtk4::FlowBox::new();
        cards_bot.set_selection_mode(gtk4::SelectionMode::None);
        cards_bot.set_homogeneous(true);
        cards_bot.set_max_children_per_line(2);
        cards_bot.set_min_children_per_line(1);
        cards_bot.set_column_spacing(14);
        cards_bot.set_row_spacing(14);
        cards_bot.set_activate_on_single_click(true);

        let bot_keys: [&'static str; 2] = ["storage", "network"];
        for card in [&disk_card, &net_card] {
            cards_bot.insert(&card.box_, -1);
            if let Some(child) = card.box_.parent() {
                child.add_css_class("card-child");
            }
        }
        let nav_bot = Rc::clone(&ctx.navigate);
        cards_bot.connect_child_activated(move |_, ch| {
            let idx = ch.index();
            if idx >= 0 {
                if let Some(&key) = bot_keys.get(idx as usize) {
                    nav_bot(key);
                }
            }
        });

        cards_wrap.append(&cards_top);
        cards_wrap.append(&cards_bot);
        root_box.append(&cards_wrap);

        // Visual-first Power presets strip (icon badge + micro-cue + 3-bar PowerMoodGauge)
        let preset_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        preset_bar.add_css_class("tile");
        preset_bar.add_css_class("monitor-panel");
        let preset_lbl = gtk4::Label::new(Some("Power moods"));
        preset_lbl.add_css_class("preset-row-label");
        preset_lbl.set_xalign(0.0);
        preset_lbl.set_valign(gtk4::Align::Center);
        preset_bar.append(&preset_lbl);

        let presets_flow = gtk4::FlowBox::new();
        presets_flow.set_selection_mode(gtk4::SelectionMode::None);
        presets_flow.set_homogeneous(true);
        presets_flow.set_min_children_per_line(1);
        presets_flow.set_max_children_per_line(3);
        presets_flow.set_column_spacing(10);
        presets_flow.set_row_spacing(8);
        presets_flow.set_hexpand(true);
        let mut preset_btns: Vec<(&'static str, gtk4::Button)> = Vec::new();
        for (sid, sname, scue, mood) in [
            (
                "quiet-study",
                "Quiet Study",
                "Silent · Cool",
                PowerMood::Quiet,
            ),
            (
                "balanced",
                "Everyday",
                "Balanced · Adaptive",
                PowerMood::Balanced,
            ),
            (
                "docked-max",
                "Docked Max",
                "Full power · Max fans",
                PowerMood::Performance,
            ),
        ] {
            let inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
            inner.set_valign(gtk4::Align::Center);

            let badge = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            badge.add_css_class("mood-icon-badge");
            badge.add_css_class(mood.css_class());
            badge.set_valign(gtk4::Align::Center);
            badge.append(&gtk4::Image::from_icon_name(mood.icon_name()));
            inner.append(&badge);

            let texts = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
            texts.set_hexpand(true);
            texts.set_valign(gtk4::Align::Center);
            let title = gtk4::Label::new(Some(sname));
            title.add_css_class("mood-title");
            title.set_xalign(0.0);
            title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            let sub = gtk4::Label::new(Some(scue));
            sub.add_css_class("mood-sub");
            sub.set_xalign(0.0);
            sub.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            texts.append(&title);
            texts.append(&sub);
            inner.append(&texts);

            inner.append(PowerMoodGauge::new(mood).widget());

            let b = gtk4::Button::new();
            b.add_css_class("mood-card");
            b.add_css_class(mood.css_class());
            b.set_focus_on_click(false);
            b.set_tooltip_text(Some(&format!("Apply {sname} ({scue})")));
            b.set_child(Some(&inner));
            let hub_s = Rc::clone(&ctx.hub);
            let toast_s = Rc::clone(&ctx.toast);
            let sid_owned = sid.to_string();
            let sname_owned = sname.to_string();
            b.connect_clicked(move |_| {
                hub_s.send(GuiCommand::ApplyScenario(sid_owned.clone()));
                toast_s(&format!("Applying {sname_owned}…"));
            });
            presets_flow.insert(&b, -1);
            if let Some(ch) = b.parent() {
                ch.set_focusable(false);
            }
            preset_btns.push((sid, b));
        }
        preset_bar.append(&presets_flow);
        let preset_more = action_button("More…", "flat", None);
        let nav_presets = Rc::clone(&ctx.navigate);
        preset_more.connect_clicked(move |_| nav_presets("performance"));
        preset_bar.append(&preset_more);
        root_box.append(&preset_bar);

        let profile_state = Rc::new(RefCell::new(None));
        let gpu_status = Rc::new(RefCell::new(None));
        let charge_limit = Rc::new(Cell::new(None));
        let init_one_shot = if fake_mode {
            None
        } else {
            asusius_core::config::load_one_shot_charge_state(&asusius_core::config::state_dir())
                .map(|s| s.restore_limit)
        };
        let one_shot_base_limit = Rc::new(Cell::new(init_one_shot));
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
            let os_c = Rc::clone(&one_shot_base_limit);
            let tog_c = Rc::clone(&toggling_bat);
            let hub = Rc::clone(&ctx.hub);
            let toast = Rc::clone(&ctx.toast);
            let toast_action = Rc::clone(&ctx.toast_action);
            let bat_lbl_w = pill_bat.label.downgrade();
            let bat_hint_w = pill_bat.hint.downgrade();
            let bat_ico_w = pill_bat.icon.downgrade();
            let bat_btn_w = pill_bat.btn.downgrade();
            pill_bat.btn.connect_clicked(move |_| {
                let sync_now = |lim: Option<i64>, os_base: Option<i64>| {
                    if let Some((txt, hint, active)) = format_hero_bat_pill(lim, os_base) {
                        if let Some(l) = bat_lbl_w.upgrade() {
                            set_label_if_changed(&l, &txt);
                        }
                        if let Some(h) = bat_hint_w.upgrade() {
                            if let Some(ht) = hint {
                                set_label_if_changed(&h, ht);
                                h.set_visible(true);
                            } else {
                                h.set_visible(false);
                            }
                        }
                        if let Some(i) = bat_ico_w.upgrade() {
                            i.set_icon_name(Some(if active {
                                "battery-full-charged-symbolic"
                            } else {
                                "battery-level-80-symbolic"
                            }));
                        }
                        if let Some(b) = bat_btn_w.upgrade() {
                            if active {
                                b.add_css_class("gold");
                            } else {
                                b.remove_css_class("gold");
                            }
                        }
                    }
                };
                if let Some(base) = os_c.get() {
                    os_c.set(None);
                    lim_c.set(Some(base));
                    tog_c.set(true);
                    sync_now(Some(base), None);
                    hub.send(GuiCommand::SetChargeLimit(base));
                } else if let Some(lim) = lim_c.get().filter(|&l| l < 100) {
                    os_c.set(Some(lim));
                    tog_c.set(true);
                    sync_now(Some(lim), Some(lim));
                    hub.send(GuiCommand::OneShotFullCharge);
                    let os_undo = Rc::clone(&os_c);
                    let lim_undo = Rc::clone(&lim_c);
                    let tog_undo = Rc::clone(&tog_c);
                    let hub_undo = Rc::clone(&hub);
                    toast_action(
                        &format!("Charging to 100% once (returns to {lim}%)"),
                        "Cancel",
                        Box::new(move || {
                            os_undo.set(None);
                            lim_undo.set(Some(lim));
                            tog_undo.set(true);
                            hub_undo.send(GuiCommand::SetChargeLimit(lim));
                        }),
                    );
                } else {
                    toast("Charge limit is already 100% — open Battery below to set a cap");
                }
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
        let prefs_init = load_prefs();
        let dismissed_setup = Rc::new(std::cell::Cell::new(prefs_init.dismissed_setup));
        let dismissed_c = Rc::clone(&dismissed_setup);
        {
            dismiss_btn.connect_clicked(glib::clone!(
                #[weak]
                setup_card,
                move |_| {
                    let mut p = load_prefs();
                    p.dismissed_setup = true;
                    let _ = save_prefs(&p);
                    dismissed_c.set(true);
                    setup_card.set_visible(false);
                }
            ));
        }

        let temp_unit = prefs_init.temp_unit;

        let mut page = Self {
            root: monitor_scroll_page(&root_box),
            ctx,
            title_lbl,
            caption_lbl,
            pills_flow,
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
            hero_therm_win,
            hero_therm_cols,
            hero_therm_sep,
            hero_cpu_throttle_badge,
            hero_cpu_val,
            hero_cpu_minis,
            hero_cpu_temp,
            hero_cpu_temp_cap,
            hero_cpu_ghz,
            hero_cpu_chart,
            hero_cpu_meta,
            hero_cpu_foot,
            hero_dgpu_name,
            hero_dgpu_badge,
            hero_dgpu_meta,
            hero_dgpu_val,
            hero_dgpu_minis,
            hero_dgpu_temp,
            hero_dgpu_temp_cap,
            hero_dgpu_ghz,
            hero_dgpu_status_sub,
            hero_dgpu_chart,
            hero_dgpu_foot,
            cards_top,
            cards_bot,
            preset_bar,
            presets_flow,
            preset_btns,
            active_scenario: None,
            dgpu_culprit_count: None,
            dgpu_culprits_requested: false,
            updates_count: None,
            mem_card,
            igpu_card,
            disk_card,
            net_card,
            bat_card,
            profile_state,
            gpu_status,
            charge_limit,
            one_shot_base_limit,
            toggling_bat,
            last_caps,
            last_daemon,
            last_static: None,
            last_snap: None,
            battery_health_pct: None,
            temp_unit,
            fake_mode,
            dismissed_setup,
        };
        page.sync_temp_labels();
        page.sync_charts_from_store();
        page
    }

    fn sync_temp_labels(&self) {
        let u = if self.temp_unit == "F" { "°F" } else { "°C" };
        set_label_if_changed(&self.hero_cpu_temp_cap, &format!("{u} pkg"));
        set_label_if_changed(&self.hero_dgpu_temp_cap, &format!("{u} gpu"));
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
        self.hero_cpu_chart.sync_from_rings(&[&store.cpu_total]);
        self.hero_dgpu_chart.sync_from_rings(&[&store.dgpu_util]);
        if let Some(c) = self.igpu_card.chart() {
            c.sync_from_rings(&[&store.igpu_util]);
        }
        if let Some(c) = self.disk_card.chart() {
            c.sync_from_rings(&[&store.disk_read_total, &store.disk_write_total]);
        }
        if let Some(c) = self.net_card.chart() {
            c.sync_from_rings(&[&store.net_rx_total, &store.net_tx_total]);
        }
        if let Some(c) = self.bat_card.chart() {
            c.sync_from_rings(&[&store.battery_watts]);
        }
    }

    fn update_header_caption(&self) {
        let mut parts: Vec<String> = Vec::new();
        if let Some(ref gs) = *self.gpu_status.borrow() {
            parts.push(gpu_mode_pill_label(gs.mode).to_string());
        }
        if let Some(lim) = self.charge_limit.get() {
            parts.push(format!("{lim}% charge limit"));
        }
        if let Some(ref snap) = self.last_snap {
            if snap.uptime_s > 0.0 {
                parts.push(format!("Up {}", fmt_duration(snap.uptime_s)));
            }
        }
        let cap_txt = if parts.is_empty() {
            "Live readings".to_string()
        } else {
            parts.join(" · ")
        };
        if self.caption_lbl.text() != cap_txt {
            self.caption_lbl.set_text(&cap_txt);
        }
    }

    fn update_pills(&self) {
        let prof = *self.profile_state.borrow();
        if let Some(p) = prof {
            let (title, icon) = profile_display_info(Some(p.as_str()));
            self.pill_prof.icon.set_icon_name(Some(icon));
            self.pill_prof.label.set_text(title);
            for cls in ["accent", "tone-quiet", "tone-balanced", "tone-performance"] {
                self.pill_prof.btn.remove_css_class(cls);
            }
            self.pill_prof
                .btn
                .add_css_class(PowerMood::from_profile(Some(p)).tone_class());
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
            for cls in ["tone-quiet", "tone-balanced", "tone-performance"] {
                self.pill_gpu.btn.remove_css_class(cls);
            }
            let (g_ico, g_tone) = match gs.mode {
                GpuMode::Integrated => ("power-profile-power-saver-symbolic", Some("tone-quiet")),
                GpuMode::AsusMuxDgpu => ("video-display-symbolic", Some("tone-performance")),
                GpuMode::Hybrid | GpuMode::Smart => {
                    ("applications-graphics-symbolic", Some("tone-balanced"))
                }
                _ => ("applications-graphics-symbolic", None),
            };
            self.pill_gpu.icon.set_icon_name(Some(g_ico));
            if let Some(t) = g_tone {
                self.pill_gpu.btn.add_css_class(t);
            }
            self.pill_gpu.set_visible(true);
        } else {
            self.pill_gpu.set_visible(false);
        }
        drop(gpu);

        if let Some((txt, hint, active)) =
            format_hero_bat_pill(self.charge_limit.get(), self.one_shot_base_limit.get())
        {
            set_label_if_changed(&self.pill_bat.label, &txt);
            if let Some(ht) = hint {
                set_label_if_changed(&self.pill_bat.hint, ht);
                self.pill_bat.hint.set_visible(true);
            } else {
                self.pill_bat.hint.set_visible(false);
            }
            self.pill_bat.icon.set_icon_name(Some(if active {
                "battery-full-charged-symbolic"
            } else {
                "battery-level-80-symbolic"
            }));
            if active {
                self.pill_bat.btn.add_css_class("gold");
                self.pill_bat
                    .btn
                    .set_tooltip_text(Some("One-shot 100% charge active — click to cancel"));
            } else {
                self.pill_bat.btn.remove_css_class("gold");
                self.pill_bat.btn.set_tooltip_text(Some(
                    if self.charge_limit.get().is_some_and(|l| l < 100) {
                        "Click to charge to 100% once (returns to limit afterwards)"
                    } else {
                        "Charge limit is 100% — open Battery below to set a cap"
                    },
                ));
            }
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
                for cls in ["gold", "tone-warm", "tone-hot"] {
                    self.pill_therm.btn.remove_css_class(cls);
                }
                if snap.cpu.throttle_active || cpu_t.is_some_and(|t| t >= 88.0) {
                    self.pill_therm.btn.add_css_class("tone-hot");
                } else if cpu_t.is_some_and(|t| t >= 72.0) {
                    self.pill_therm.btn.add_css_class("tone-warm");
                }
                self.pill_therm.set_visible(true);
            } else {
                self.pill_therm.set_visible(false);
            }
        }
        self.sync_preset_cards();
    }

    fn sync_preset_cards(&self) {
        let active_id = self.active_scenario.as_deref();
        for &(sid, ref btn) in &self.preset_btns {
            if active_id == Some(sid) {
                btn.add_css_class("mood-card-active");
            } else {
                btn.remove_css_class("mood-card-active");
            }
        }
    }

    fn sync_setup_card(&self) {
        if self.fake_mode || self.dismissed_setup.get() {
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
                    "No ASUS sysfs firmware controls responded (on older kernels, optional asusd may help). Monitoring, display, and updates still work normally.",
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
        if let Some(lim) = snap.battery.charge_limit {
            if !self.toggling_bat.get() {
                self.charge_limit.set(Some(lim));
                if lim < 100 {
                    self.one_shot_base_limit.set(None);
                }
            }
        }
        self.update_header_caption();

        let store_arc = self.ctx.hub.telemetry_store();
        let store_guard = store_arc.lock().ok();
        if let Some(ref store) = store_guard {
            self.sync_charts_with_store(store);
        }
        let latest_t = store_guard.as_ref().map(|s| s.latest_mono_t).unwrap_or(0.0);

        // Hero CPU (utilization primary, live °C pkg + GHz avg, utilization sparkline)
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
        set_label_if_changed(
            &self.hero_cpu_val,
            &format_hero_util(Some(snap.cpu.total_pct)),
        );
        set_label_if_changed(&self.hero_cpu_meta, &format_hero_cpu_meta(cpu_rpm));
        set_label_if_changed(
            &self.hero_cpu_temp,
            &self.fmt_temp_num(snap.fans.cpu_temp_c.or(snap.cpu.temp_c)),
        );
        set_label_if_changed(&self.hero_cpu_ghz, &format_hero_clock_ghz(snap.cpu.avg_mhz));
        self.hero_cpu_throttle_badge
            .set_visible(snap.cpu.throttle_active);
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
            cpu_foot.push_str(&format!(" · max {m:.0}%"));
        }
        if snap.cpu.throttle_active {
            cpu_foot.push_str(" · THROTTLING");
        }
        set_label_if_changed(&self.hero_cpu_foot, &cpu_foot);

        let raw_dgpu = snap
            .dgpu
            .name
            .as_deref()
            .or_else(|| {
                self.last_static
                    .as_ref()
                    .and_then(|s| s.dgpu_name.as_deref())
            })
            .unwrap_or("NVIDIA graphics");
        let short_dgpu = raw_dgpu
            .replace("NVIDIA GeForce ", "GeForce ")
            .replace(" Laptop GPU", "");
        set_label_if_changed(&self.hero_dgpu_name, &short_dgpu);

        let rt = snap.dgpu.runtime_status.as_deref().unwrap_or("");
        let sl = snap.dgpu.state_label.as_deref().unwrap_or("");
        let dgpu_sleeping = snap.dgpu.present
            && (!snap.dgpu.active
                || sl == "suspended"
                || sl == "sleeping"
                || sl == "idle-released");
        if sl == "lost" || rt == "error" || !snap.dgpu.present {
            self.hero_dgpu_val.remove_css_class("hero-temp-val");
            self.hero_dgpu_val.add_css_class("hero-temp-status");
            set_label_if_changed(
                &self.hero_dgpu_val,
                if snap.dgpu.present {
                    "Unavailable"
                } else {
                    "–"
                },
            );
            self.hero_dgpu_meta.set_visible(false);
            self.hero_dgpu_minis.set_visible(false);
            self.hero_dgpu_status_sub.set_visible(true);
            if snap.dgpu.present {
                set_pill_tone(&self.hero_dgpu_badge, "Lost", "err");
                self.hero_dgpu_badge.set_visible(true);
            } else {
                self.hero_dgpu_badge.set_visible(false);
            }
            set_label_if_changed(
                &self.hero_dgpu_status_sub,
                if snap.dgpu.present {
                    "Driver lost GPU"
                } else {
                    "No discrete GPU"
                },
            );
            set_label_if_changed(
                &self.hero_dgpu_foot,
                if snap.dgpu.present {
                    "Driver lost GPU — restart usually recovers it"
                } else {
                    "No discrete GPU detected"
                },
            );
            self.hero_dgpu_chart
                .set_empty_state(ChartEmptyState::Unavailable(
                    if snap.dgpu.present {
                        "Driver lost GPU"
                    } else {
                        "No discrete GPU detected"
                    }
                    .into(),
                ));
            self.hero_dgpu_chart.widget().set_visible(true);
        } else if dgpu_sleeping {
            self.hero_dgpu_val.remove_css_class("hero-temp-val");
            self.hero_dgpu_val.add_css_class("hero-temp-status");
            let is_idle_rel = sl == "idle-released";
            set_label_if_changed(
                &self.hero_dgpu_val,
                if is_idle_rel { "Idle" } else { "Sleeping" },
            );
            self.hero_dgpu_meta.set_visible(false);
            self.hero_dgpu_minis.set_visible(false);
            self.hero_dgpu_status_sub.set_visible(true);
            set_pill_tone(
                &self.hero_dgpu_badge,
                if is_idle_rel { "Idle" } else { "D3cold" },
                "sleeping",
            );
            self.hero_dgpu_badge.set_visible(true);
            set_label_if_changed(
                &self.hero_dgpu_status_sub,
                if is_idle_rel {
                    "Polling paused"
                } else {
                    "Powered down"
                },
            );
            set_label_if_changed(
                &self.hero_dgpu_foot,
                if is_idle_rel {
                    "Idle · polling paused"
                } else {
                    "D3cold · 0 W · sensors paused"
                },
            );
            self.hero_dgpu_chart
                .set_empty_state(ChartEmptyState::Sleeping(
                    if is_idle_rel {
                        "Idle · polling paused"
                    } else {
                        "D3cold · 0 W"
                    }
                    .into(),
                ));
            self.hero_dgpu_chart.widget().set_visible(true);
        } else {
            self.hero_dgpu_val.remove_css_class("hero-temp-status");
            self.hero_dgpu_val.add_css_class("hero-temp-val");
            set_label_if_changed(&self.hero_dgpu_val, &format_hero_util(snap.dgpu.util_pct));
            self.hero_dgpu_badge.set_visible(false);
            set_label_if_changed(
                &self.hero_dgpu_meta,
                &format_hero_dgpu_meta(gpu_rpm, snap.dgpu.power_w),
            );
            self.hero_dgpu_meta.set_visible(true);
            set_label_if_changed(
                &self.hero_dgpu_temp,
                &self.fmt_temp_num(snap.dgpu.temp_c.or(snap.fans.dgpu_temp_c)),
            );
            set_label_if_changed(
                &self.hero_dgpu_ghz,
                &format_hero_clock_ghz(snap.dgpu.gr_mhz.map(f64::from)),
            );
            self.hero_dgpu_status_sub.set_visible(false);
            self.hero_dgpu_minis
                .set_visible(self.hero_cpu_minis.is_visible());
            let dgpu_max = store_guard
                .as_ref()
                .and_then(|s| ring_window_stats(&s.dgpu_util, latest_t, WINDOW_S))
                .map(|(_, hi)| hi);
            let v_tot = snap.dgpu.vram_total_bytes.or_else(|| {
                self.last_static
                    .as_ref()
                    .and_then(|s| s.dgpu_vram_total_bytes)
            });
            let mut gpu_parts: Vec<String> = Vec::new();
            if let (Some(u), Some(t)) = (snap.dgpu.vram_used_bytes, v_tot) {
                gpu_parts.push(format!("VRAM {} of {}", fmt_bytes(u), fmt_bytes(t)));
            }
            if let Some(m) = dgpu_max {
                gpu_parts.push(format!("max {m:.0}%"));
            }
            let gpu_foot_txt = if gpu_parts.is_empty() {
                "Active".to_string()
            } else {
                gpu_parts.join(" · ")
            };
            set_label_if_changed(&self.hero_dgpu_foot, &gpu_foot_txt);
            self.hero_dgpu_chart
                .set_empty_state(ChartEmptyState::ReadingSensors);
            self.hero_dgpu_chart.widget().set_visible(true);
        }

        // 2. Memory
        let total = snap.mem.total_bytes;
        let used = snap.mem.used_bytes;
        if total > 0 {
            let total_gib = (total as f64) / GIB;
            self.mem_card.set_value(
                &format!("{:.1}", (used as f64) / GIB),
                &format!("GiB of {:.1}", total_gib),
            );
            let cache_tot = snap
                .mem
                .cached_bytes
                .saturating_add(snap.mem.buffers_bytes)
                .saturating_add(snap.mem.sreclaimable_bytes)
                .saturating_sub(snap.mem.shmem_bytes)
                .min(snap.mem.available_bytes);
            self.mem_card.set_memory_rack(MemoryRackSample {
                total_bytes: total,
                used_bytes: used,
                cache_bytes: cache_tot,
                available_bytes: snap.mem.available_bytes,
                swap_used_bytes: snap.mem.swap_used_bytes,
                swap_total_bytes: snap.mem.swap_total_bytes,
            });
            self.mem_card.set_foot(&format!(
                "{:.0}% in use · cache {}",
                snap.mem.used_pct(),
                fmt_bytes(cache_tot)
            ));
        } else {
            self.mem_card.set_value("–", "GiB");
            self.mem_card.set_memory_rack(MemoryRackSample::default());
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

        // 3. iGPU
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

        // 4. Storage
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
        self.readiness_card.set_visible(r.tone != "ok");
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
                if thr < 100 {
                    self.one_shot_base_limit.set(None);
                }
            }
        }
        self.active_scenario = status.active_scenario.clone();
        self.update_pills();
        self.update_header_caption();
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
        self.hero_therm_cols.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.hero_therm_sep.set_orientation(if narrow {
            gtk4::Orientation::Horizontal
        } else {
            gtk4::Orientation::Vertical
        });
        self.hero_therm_cols
            .set_spacing(if narrow { 14 } else { 20 });
        self.hero_cpu_minis.set_visible(level < 3);
        let dgpu_awake = self.last_snap.as_ref().is_some_and(|s| {
            s.dgpu.present && s.dgpu.active && s.dgpu.runtime_status.as_deref() != Some("error")
        });
        self.hero_dgpu_minis.set_visible(level < 3 && dgpu_awake);
        self.cards_top
            .set_max_children_per_line(if level >= 3 { 1 } else { 3 });
        self.cards_bot
            .set_max_children_per_line(if level >= 3 { 1 } else { 2 });
        self.preset_bar.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        self.hero_therm_win.set_visible(!narrow);
        self.pills_flow.set_max_children_per_line(if level >= 3 {
            1
        } else if narrow {
            2
        } else {
            6
        });
        self.presets_flow
            .set_max_children_per_line(if narrow { 1 } else { 3 });
        let compact = level >= 3;
        for card in [
            &self.mem_card,
            &self.igpu_card,
            &self.disk_card,
            &self.net_card,
            &self.bat_card,
        ] {
            card.set_compact(compact);
        }
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::GpuStatusLoaded(Ok(gs)) => {
                *self.gpu_status.borrow_mut() = Some(gs.clone());
                self.update_pills();
                self.update_header_caption();
            }
            GuiEvent::CapabilitiesLoaded { dmi, caps } => {
                self.title_lbl.set_text(&clean_model_heading(dmi));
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
                let mut dirty = false;
                if let Some(p_str) = ipc.data.get("profile").and_then(|v| v.as_str()) {
                    if let Ok(parsed) = Profile::parse(p_str) {
                        *self.profile_state.borrow_mut() = Some(parsed);
                        dirty = true;
                    }
                }
                if let Some(sc_v) = ipc
                    .data
                    .get("active_scenario")
                    .or_else(|| ipc.data.get("scenario"))
                {
                    self.active_scenario = sc_v.as_str().map(ToString::to_string);
                    dirty = true;
                }
                if dirty {
                    self.update_pills();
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

    #[test]
    fn hero_util_and_meta_formatters_clamp_and_handle_missing() {
        assert_eq!(format_hero_util(None), "–");
        assert_eq!(format_hero_util(Some(f64::NAN)), "–");
        assert_eq!(format_hero_util(Some(f64::INFINITY)), "–");
        assert_eq!(format_hero_util(Some(0.0)), "0%");
        assert_eq!(format_hero_util(Some(-0.0)), "0%");
        assert_eq!(format_hero_util(Some(19.4)), "19%");
        assert_eq!(format_hero_util(Some(98.6)), "99%");
        assert_eq!(format_hero_util(Some(120.0)), "100%");
        assert_eq!(format_hero_util(Some(-5.0)), "0%");

        assert_eq!(format_hero_cpu_meta(Some(3400)), "3,400 rpm");
        assert_eq!(format_hero_cpu_meta(None), "–");
        assert_eq!(
            format_hero_dgpu_meta(Some(3600), Some(53.5)),
            "3,600 rpm · 53.5 W"
        );
        assert_eq!(format_hero_dgpu_meta(None, None), "– · –");

        assert_eq!(format_hero_clock_ghz(Some(2450.0)), "2.45");
        assert_eq!(format_hero_clock_ghz(None), "–");
        assert_eq!(format_hero_clock_ghz(Some(f64::NAN)), "–");

        assert_eq!(format_hero_bat_pill(None, None), None);
        assert_eq!(
            format_hero_bat_pill(Some(80), None),
            Some(("Limit 80%".into(), Some("100% once"), false))
        );
        assert_eq!(
            format_hero_bat_pill(Some(100), None),
            Some(("Limit 100%".into(), None, false))
        );
        assert_eq!(
            format_hero_bat_pill(Some(100), Some(80)),
            Some(("100% once (→ 80%)".into(), Some("Cancel"), true))
        );
    }
}
