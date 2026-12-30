// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Opt-in headless QA self-audit, memory measurement, and leak soak harness (`--features qa`).

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use serde::{Deserialize, Serialize};

use crate::shell::{build_main_window_qa, init_app_theme_and_actions};
use crate::theme::{ThemeStyles, APP_ID};
use crate::viewmodels::NAV_ENTRIES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProcMemSnapshot {
    pub rss_kib: u64,
    pub pss_kib: u64,
    pub swap_pss_kib: u64,
    pub rss_anon_kib: u64,
    pub rss_file_kib: u64,
}

impl ProcMemSnapshot {
    pub fn rss_mib(&self) -> f64 {
        (self.rss_kib as f64) / 1024.0
    }

    pub fn pss_mib(&self) -> f64 {
        (self.pss_kib as f64) / 1024.0
    }

    pub fn pss_anon_mib(&self) -> f64 {
        (self.rss_anon_kib as f64) / 1024.0
    }

    pub fn swap_pss_mib(&self) -> f64 {
        (self.swap_pss_kib as f64) / 1024.0
    }

    pub fn total_mib(&self) -> f64 {
        self.rss_mib() + self.swap_pss_mib()
    }
}

fn parse_kib_field(val: &str) -> Option<u64> {
    val.split_whitespace().next()?.parse::<u64>().ok()
}

pub fn parse_smaps_rollup(text: &str) -> ProcMemSnapshot {
    let mut snap = ProcMemSnapshot::default();
    let mut pss_anon_fallback = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let Some(kib) = parse_kib_field(v.trim()) else {
            continue;
        };
        match k.trim() {
            "Rss" => snap.rss_kib = kib,
            "Pss" => snap.pss_kib = kib,
            "SwapPss" => snap.swap_pss_kib = kib,
            "Anonymous" => snap.rss_anon_kib = kib,
            "Pss_Anon" => pss_anon_fallback = Some(kib),
            "Pss_File" => snap.rss_file_kib = kib,
            _ => {}
        }
    }
    if snap.rss_anon_kib == 0 {
        if let Some(pa) = pss_anon_fallback {
            snap.rss_anon_kib = pa;
        }
    }
    snap
}

pub fn parse_proc_status_fallback(text: &str) -> ProcMemSnapshot {
    let mut snap = ProcMemSnapshot::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let Some(kib) = parse_kib_field(v.trim()) else {
            continue;
        };
        match k.trim() {
            "VmRSS" => snap.rss_kib = kib,
            "VmSwap" => snap.swap_pss_kib = kib,
            _ => {}
        }
    }
    snap.pss_kib = snap.rss_kib;
    snap
}

pub fn read_self_memory() -> ProcMemSnapshot {
    if let Ok(txt) = fs::read_to_string("/proc/self/smaps_rollup") {
        let s = parse_smaps_rollup(&txt);
        if s.rss_kib > 0 || s.pss_kib > 0 {
            return s;
        }
    }
    fs::read_to_string("/proc/self/status")
        .map(|t| parse_proc_status_fallback(&t))
        .unwrap_or_default()
}

const NVIDIA_LIB_PATTERNS: [&str; 5] = [
    "libnvidia",
    "libegl_nvidia",
    "libglx_nvidia",
    "nvidia_icd",
    "libcuda",
];

pub fn find_nvidia_gl_mappings(maps_text: &str) -> Vec<String> {
    let mut hits = BTreeSet::new();
    for line in maps_text.lines() {
        let path = line.split_whitespace().nth(5).unwrap_or("");
        if path.is_empty() || path.starts_with('[') {
            continue;
        }
        let low = path.to_ascii_lowercase();
        if NVIDIA_LIB_PATTERNS.iter().any(|pat| low.contains(pat)) {
            hits.insert(path.to_string());
        }
    }
    hits.into_iter().collect()
}

pub fn read_self_nvidia_maps() -> Vec<String> {
    fs::read_to_string("/proc/self/maps")
        .map(|t| find_nvidia_gl_mappings(&t))
        .unwrap_or_default()
}

pub fn read_dgpu_power_states_under(pci_devices_dir: &Path) -> Vec<(String, String)> {
    let Ok(rd) = fs::read_dir(pci_devices_dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    let mut out = Vec::new();
    for dev in entries {
        let Ok(vendor) = fs::read_to_string(dev.join("vendor")) else {
            continue;
        };
        if !vendor.trim().eq_ignore_ascii_case("0x10de") {
            continue;
        }
        let bdf = dev
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let state = fs::read_to_string(dev.join("power_state"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".into());
        out.push((bdf, state));
    }
    out
}

pub fn read_dgpu_power_states() -> Vec<(String, String)> {
    read_dgpu_power_states_under(Path::new("/sys/bus/pci/devices"))
}

pub const BUDGET_MAX_RSS_MIB: f64 = 75.0;
pub const BUDGET_MAX_PSS_MIB: f64 = 48.0;
pub const BUDGET_MAX_PSS_ANON_MIB: f64 = 22.0;
pub const BUDGET_MAX_SWAP_PSS_MIB: f64 = 0.5;
pub const BUDGET_MAX_DRIFT_MIB: f64 = 5.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoakThresholds {
    pub max_rss_mib: f64,
    pub max_pss_mib: f64,
    pub max_pss_anon_mib: f64,
    pub max_swap_pss_mib: f64,
    pub max_drift_mib: f64,
    pub allow_nvidia_maps: bool,
}

impl Default for SoakThresholds {
    /// Unified defaults for a solitary `N=1` headless Mutter session where GTK4,
    /// Libadwaita, librsvg, and font mappings contribute a ~25 MiB `Pss_File` floor.
    fn default() -> Self {
        Self {
            max_rss_mib: BUDGET_MAX_RSS_MIB,
            max_pss_mib: BUDGET_MAX_PSS_MIB,
            max_pss_anon_mib: BUDGET_MAX_PSS_ANON_MIB,
            max_swap_pss_mib: BUDGET_MAX_SWAP_PSS_MIB,
            max_drift_mib: BUDGET_MAX_DRIFT_MIB,
            allow_nvidia_maps: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WidgetRect {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub interactive: bool,
}

/// Detect bounding-box collisions among sibling widgets exceeding `min_overlap_px` in both axes.
pub fn detect_sibling_collisions(rects: &[WidgetRect], min_overlap_px: f64) -> Vec<String> {
    let mut hits = Vec::new();
    for (i, a) in rects.iter().enumerate() {
        if a.w <= 0.5 || a.h <= 0.5 {
            continue;
        }
        for b in rects.iter().skip(i + 1) {
            if b.w <= 0.5 || b.h <= 0.5 {
                continue;
            }
            let ix = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
            let iy = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
            if ix > min_overlap_px && iy > min_overlap_px {
                hits.push(format!(
                    "{} overlaps {} by {:.0}x{:.0}px",
                    a.name, b.name, ix, iy
                ));
            }
        }
    }
    hits
}

/// Verify that an icon-only interactive button exposes a tooltip or accessible label.
pub fn check_icon_button_a11y(
    widget_name: &str,
    has_visible_text: bool,
    tooltip: Option<&str>,
    accessible_label: Option<&str>,
) -> Option<String> {
    if has_visible_text {
        return None;
    }
    let has_tooltip = tooltip.is_some_and(|s| !s.trim().is_empty());
    let has_a11y = accessible_label.is_some_and(|s| !s.trim().is_empty());
    if has_tooltip || has_a11y {
        None
    } else {
        Some(format!(
            "icon-only button {widget_name} has no tooltip or accessible name"
        ))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageLayoutFindings {
    pub collisions: Vec<String>,
    pub hscroll_overflows: Vec<String>,
    pub missing_a11y: Vec<String>,
}

fn describe_widget(w: &gtk4::Widget) -> String {
    let ty = w.type_().name();
    let name = w.widget_name();
    if !name.is_empty() && name != ty {
        format!("{ty}#{name}")
    } else {
        ty.to_string()
    }
}

fn is_interactive_or_text(w: &gtk4::Widget) -> bool {
    w.is::<gtk4::Button>()
        || w.is::<gtk4::ToggleButton>()
        || w.is::<gtk4::MenuButton>()
        || w.is::<gtk4::DropDown>()
        || w.is::<gtk4::Switch>()
        || w.is::<gtk4::Scale>()
        || w.is::<gtk4::Entry>()
        || w.is::<gtk4::SpinButton>()
        || w.is::<gtk4::Label>()
}

fn has_visible_text_descendant(w: &gtk4::Widget, depth: usize) -> bool {
    if depth > 16 || !w.is_visible() {
        return false;
    }
    if let Ok(lbl) = w.clone().downcast::<gtk4::Label>() {
        if !lbl.text().trim().is_empty() {
            return true;
        }
    }
    if let Ok(btn) = w.clone().downcast::<gtk4::Button>() {
        if btn.label().is_some_and(|s| !s.trim().is_empty()) {
            return true;
        }
    }
    if let Ok(mb) = w.clone().downcast::<gtk4::MenuButton>() {
        if mb.label().is_some_and(|s| !s.trim().is_empty()) {
            return true;
        }
    }
    let mut cur = w.first_child();
    while let Some(child) = cur {
        if has_visible_text_descendant(&child, depth + 1) {
            return true;
        }
        cur = child.next_sibling();
    }
    false
}

fn collect_overlay_targets(
    w: &gtk4::Widget,
    overlay: &gtk4::Widget,
    out: &mut Vec<WidgetRect>,
    depth: usize,
) {
    if depth > 48 || !w.is_visible() || !w.is_mapped() {
        return;
    }
    if is_interactive_or_text(w) {
        if let Some(b) = w.compute_bounds(overlay) {
            out.push(WidgetRect {
                name: describe_widget(w),
                x: f64::from(b.x()),
                y: f64::from(b.y()),
                w: f64::from(b.width()),
                h: f64::from(b.height()),
                interactive: true,
            });
        }
    }
    let mut cur = w.first_child();
    while let Some(child) = cur {
        collect_overlay_targets(&child, overlay, out, depth + 1);
        cur = child.next_sibling();
    }
}

fn inspect_widget_recursive(
    w: &gtk4::Widget,
    findings: &mut PageLayoutFindings,
    depth: usize,
    in_composite_a11y: bool,
) {
    if depth > 64 || !w.is_visible() || !w.is_mapped() {
        return;
    }

    if w.is::<gtk4::Box>() || w.is::<gtk4::Grid>() {
        let mut rects = Vec::new();
        let mut cur = w.first_child();
        while let Some(child) = cur {
            if child.is_visible() && child.is_mapped() {
                if let Some(b) = child.compute_bounds(w) {
                    rects.push(WidgetRect {
                        name: describe_widget(&child),
                        x: f64::from(b.x()),
                        y: f64::from(b.y()),
                        w: f64::from(b.width()),
                        h: f64::from(b.height()),
                        interactive: is_interactive_or_text(&child),
                    });
                }
            }
            cur = child.next_sibling();
        }
        findings
            .collisions
            .extend(detect_sibling_collisions(&rects, 2.0));
    }

    if let Ok(overlay) = w.clone().downcast::<gtk4::Overlay>() {
        let main_child = overlay.child();
        let mut overlay_children = Vec::new();
        let mut cur = w.first_child();
        while let Some(child) = cur {
            if main_child.as_ref() != Some(&child) && child.is_visible() && child.is_mapped() {
                if let Some(b) = child.compute_bounds(w) {
                    overlay_children.push(WidgetRect {
                        name: describe_widget(&child),
                        x: f64::from(b.x()),
                        y: f64::from(b.y()),
                        w: f64::from(b.width()),
                        h: f64::from(b.height()),
                        interactive: true,
                    });
                }
            }
            cur = child.next_sibling();
        }
        if !overlay_children.is_empty() {
            findings
                .collisions
                .extend(detect_sibling_collisions(&overlay_children, 2.0));
            if let Some(main_w) = main_child {
                let mut targets = Vec::new();
                collect_overlay_targets(&main_w, w, &mut targets, 0);
                for oc in &overlay_children {
                    for target in &targets {
                        let ix = (oc.x + oc.w).min(target.x + target.w) - oc.x.max(target.x);
                        let iy = (oc.y + oc.h).min(target.y + target.h) - oc.y.max(target.y);
                        if ix > 2.0 && iy > 2.0 {
                            findings.collisions.push(format!(
                                "overlay {} obscures {} by {:.0}x{:.0}px",
                                oc.name, target.name, ix, iy
                            ));
                        }
                    }
                }
            }
        }
    }

    if let Ok(sw) = w.clone().downcast::<gtk4::ScrolledWindow>() {
        if sw.hscrollbar_policy() == gtk4::PolicyType::Never && !sw.has_css_class("allow-hscroll") {
            let hadj = sw.hadjustment();
            let upper = hadj.upper();
            let page = hadj.page_size();
            if page > 1.0 && upper > page + 2.0 {
                findings.hscroll_overflows.push(format!(
                    "{}: content width {:.0}px exceeds viewport {:.0}px",
                    describe_widget(w),
                    upper,
                    page
                ));
            }
        }
    }

    let is_button_ctrl = w.is::<gtk4::Button>()
        || w.is::<gtk4::ToggleButton>()
        || w.is::<gtk4::MenuButton>()
        || w.is::<gtk4::ColorDialogButton>()
        || w.is::<adw::SplitButton>();

    if !in_composite_a11y && is_button_ctrl {
        let visible_text = has_visible_text_descendant(w, 0);
        let tip = w.tooltip_text().map(|s| s.to_string());
        let wname = w.widget_name();
        let a11y_marker = wname.strip_prefix("a11y:").filter(|s| !s.trim().is_empty());
        if let Some(msg) = check_icon_button_a11y(
            &describe_widget(w),
            visible_text,
            tip.as_deref(),
            a11y_marker,
        ) {
            findings.missing_a11y.push(msg);
        }
    }

    let suppress_child_a11y = in_composite_a11y
        || is_button_ctrl
        || w.is::<gtk4::DropDown>()
        || w.is::<gtk4::SpinButton>()
        || w.is::<adw::ComboRow>()
        || w.is::<adw::SpinRow>();

    let mut cur = w.first_child();
    while let Some(child) = cur {
        inspect_widget_recursive(&child, findings, depth + 1, suppress_child_a11y);
        cur = child.next_sibling();
    }
}

/// Inspect a realized page subtree for widget bounding collisions, horizontal overflow,
/// and unlabeled icon-only buttons.
pub fn inspect_page_layout(root: &gtk4::Widget) -> PageLayoutFindings {
    let mut findings = PageLayoutFindings::default();
    inspect_widget_recursive(root, &mut findings, 0, false);
    findings
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoakSample {
    pub sweep: usize,
    pub elapsed_s: f64,
    pub rss_mib: f64,
    pub pss_mib: f64,
    #[serde(default)]
    pub pss_anon_mib: f64,
    pub swap_pss_mib: f64,
    pub live_pages: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoakReport {
    pub passed: bool,
    pub renderer: String,
    pub sweeps_completed: usize,
    pub peak_rss_mib: f64,
    pub peak_pss_mib: f64,
    pub peak_pss_anon_mib: f64,
    pub peak_swap_pss_mib: f64,
    pub drift_mib: f64,
    pub nvidia_mappings: Vec<String>,
    pub dgpu_power_states: Vec<(String, String)>,
    pub samples: Vec<SoakSample>,
    pub violations: Vec<String>,
}

pub fn evaluate_soak(
    renderer: &str,
    samples: &[SoakSample],
    nvidia_maps: &[String],
    dgpu_states: &[(String, String)],
    limits: &SoakThresholds,
) -> SoakReport {
    let mut violations = Vec::new();
    if samples.is_empty() {
        violations.push("no soak samples recorded".into());
    }
    let peak_rss = samples.iter().map(|s| s.rss_mib).fold(0.0_f64, f64::max);
    let peak_pss = samples.iter().map(|s| s.pss_mib).fold(0.0_f64, f64::max);
    let peak_pss_anon = samples
        .iter()
        .map(|s| s.pss_anon_mib)
        .fold(0.0_f64, f64::max);
    let peak_swap = samples
        .iter()
        .map(|s| s.swap_pss_mib)
        .fold(0.0_f64, f64::max);

    let baseline = samples
        .get(1)
        .or_else(|| samples.first())
        .map(|s| s.rss_mib + s.swap_pss_mib)
        .unwrap_or(0.0);
    let last_total = samples
        .last()
        .map(|s| s.rss_mib + s.swap_pss_mib)
        .unwrap_or(0.0);
    let drift_mib = last_total - baseline;

    if peak_rss > limits.max_rss_mib {
        violations.push(format!(
            "peak RSS {:.2} MiB exceeded limit {:.2} MiB",
            peak_rss, limits.max_rss_mib
        ));
    }
    if peak_pss > limits.max_pss_mib {
        violations.push(format!(
            "peak PSS {:.2} MiB exceeded limit {:.2} MiB",
            peak_pss, limits.max_pss_mib
        ));
    }
    if peak_pss_anon > limits.max_pss_anon_mib {
        violations.push(format!(
            "peak Pss_Anon {:.2} MiB exceeded limit {:.2} MiB",
            peak_pss_anon, limits.max_pss_anon_mib
        ));
    }
    if peak_swap > limits.max_swap_pss_mib {
        violations.push(format!(
            "peak SwapPss {:.2} MiB exceeded limit {:.2} MiB",
            peak_swap, limits.max_swap_pss_mib
        ));
    }
    if drift_mib > limits.max_drift_mib {
        violations.push(format!(
            "memory drift +{:.2} MiB exceeded limit {:.2} MiB",
            drift_mib, limits.max_drift_mib
        ));
    }
    if !limits.allow_nvidia_maps && !nvidia_maps.is_empty() {
        violations.push(format!(
            "forbidden NVIDIA GL/EGL mappings loaded: {}",
            nvidia_maps.join(", ")
        ));
    }

    SoakReport {
        passed: violations.is_empty(),
        renderer: renderer.to_string(),
        sweeps_completed: samples.len(),
        peak_rss_mib: peak_rss,
        peak_pss_mib: peak_pss,
        peak_pss_anon_mib: peak_pss_anon,
        peak_swap_pss_mib: peak_swap,
        drift_mib,
        nvidia_mappings: nvidia_maps.to_vec(),
        dgpu_power_states: dgpu_states.to_vec(),
        samples: samples.to_vec(),
        violations,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditPageResult {
    pub key: String,
    pub width: i32,
    pub height: i32,
    pub allocated_w: i32,
    pub allocated_h: i32,
    pub overflow_x: bool,
    pub ok: bool,
    pub note: String,
    #[serde(default)]
    pub text_scale: f64,
    #[serde(default)]
    pub scenario: String,
    #[serde(default)]
    pub collisions: Vec<String>,
    #[serde(default)]
    pub hscroll_overflows: Vec<String>,
    #[serde(default)]
    pub missing_a11y: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QaAuditReport {
    pub passed: bool,
    pub renderer: String,
    pub pages_checked: usize,
    #[serde(default)]
    pub scenario: String,
    pub results: Vec<AuditPageResult>,
    pub memory: ProcMemSnapshot,
    pub nvidia_mappings: Vec<String>,
    pub dgpu_power_states: Vec<(String, String)>,
}

pub fn format_qa_markdown(audit: Option<&QaAuditReport>, soak: Option<&SoakReport>) -> String {
    let mut lines = vec!["# Asusius Native GTK4 QA Report\n".to_string()];
    if let Some(a) = audit {
        lines.push(format!(
            "## Layout & Responsive Audit ({})",
            if a.passed { "PASSED" } else { "FAILED" }
        ));
        lines.push(format!(
            "- Renderer: `{}` | Scenario: `{}` | Checks: `{}` | RSS: `{:.2} MiB` | PSS: `{:.2} MiB` | Pss_Anon: `{:.2} MiB` | SwapPss: `{:.2} MiB` | NVIDIA maps: `{}`",
            a.renderer,
            if a.scenario.is_empty() { "default" } else { &a.scenario },
            a.pages_checked,
            a.memory.rss_mib(),
            a.memory.pss_mib(),
            a.memory.pss_anon_mib(),
            a.memory.swap_pss_mib(),
            a.nvidia_mappings.len()
        ));
        for (bdf, pst) in &a.dgpu_power_states {
            lines.push(format!("- dGPU `{bdf}`: `{pst}`"));
        }
        let fails: Vec<&AuditPageResult> = a.results.iter().filter(|r| !r.ok).collect();
        if fails.is_empty() {
            lines.push(
                "- All 21 pages passed responsive geometry, collision, scroll, and accessibility checks.\n"
                    .into(),
            );
        } else {
            for f in fails {
                lines.push(format!(
                    "- FAIL `{}` ({}x{} @ {:.0}%): alloc={}x{} collisions={} hscroll={} a11y={} note={}",
                    f.key,
                    f.width,
                    f.height,
                    if f.text_scale > 0.0 { f.text_scale * 100.0 } else { 100.0 },
                    f.allocated_w,
                    f.allocated_h,
                    f.collisions.len(),
                    f.hscroll_overflows.len(),
                    f.missing_a11y.len(),
                    f.note
                ));
            }
            lines.push(String::new());
        }
    }
    if let Some(s) = soak {
        lines.push(format!(
            "## Memory Soak Gate ({})",
            if s.passed { "PASSED" } else { "FAILED" }
        ));
        lines.push(format!(
            "- Sweeps: `{}` | Peak RSS: `{:.2} MiB` | Peak PSS: `{:.2} MiB` | Peak Pss_Anon: `{:.2} MiB` | Peak SwapPss: `{:.2} MiB` | Drift: `{:+.2} MiB`",
            s.sweeps_completed,
            s.peak_rss_mib,
            s.peak_pss_mib,
            s.peak_pss_anon_mib,
            s.peak_swap_pss_mib,
            s.drift_mib
        ));
        if s.violations.is_empty() {
            lines.push("- Violations: none\n".into());
        } else {
            for v in &s.violations {
                lines.push(format!("- Violation: {v}"));
            }
            lines.push(String::new());
        }
    }
    lines.join("\n")
}

#[derive(Debug, Clone)]
pub enum QaRunMode {
    Audit {
        text_scale: Option<f64>,
        scenario: String,
    },
    Measure,
    Soak {
        sweeps: usize,
        duration_secs: Option<u64>,
    },
    Screenshots {
        out_dir: PathBuf,
    },
}

pub fn run_qa_app(
    mode: QaRunMode,
    renderer: String,
    report_path: Option<PathBuf>,
) -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();

    let styles_holder: Rc<RefCell<Option<Rc<ThemeStyles>>>> = Rc::new(RefCell::new(None));
    app.connect_startup(glib::clone!(
        #[strong]
        styles_holder,
        move |app| {
            init_app_theme_and_actions(app, &styles_holder);
        }
    ));

    let passed = Rc::new(Cell::new(true));
    let passed_c = Rc::clone(&passed);
    let started = Rc::new(Cell::new(false));

    app.connect_activate(move |app| {
        if started.get() {
            return;
        }
        started.set(true);
        let (win, ctrl) = build_main_window_qa(app, "dashboard");
        win.present();

        let app_c = app.clone();
        let mode_c = mode.clone();
        let rend_c = renderer.clone();
        let rep_c = report_path.clone();
        let p_flag = Rc::clone(&passed_c);

        glib::MainContext::default().spawn_local(async move {
            let _ = wait_for_allocation(&ctrl, Duration::from_millis(120), Duration::from_secs(4))
                .await;
            let ok = match mode_c {
                QaRunMode::Audit {
                    text_scale,
                    scenario,
                } => run_audit(&ctrl, &rend_c, text_scale, &scenario, rep_c.as_deref()).await,
                QaRunMode::Measure => run_measure(&ctrl, &rend_c, rep_c.as_deref()).await,
                QaRunMode::Soak {
                    sweeps,
                    duration_secs,
                } => run_soak(&ctrl, &rend_c, sweeps, duration_secs, rep_c.as_deref()).await,
                QaRunMode::Screenshots { out_dir } => run_screenshots(&ctrl, &out_dir).await,
            };
            p_flag.set(ok);
            ctrl.close();
            glib::timeout_future(Duration::from_millis(80)).await;
            app_c.quit();
        });
    });

    let empty: [&str; 0] = [];
    let code = app.run_with_args(&empty);
    if !passed.get() {
        return glib::ExitCode::FAILURE;
    }
    code
}

async fn wait_for_allocation(
    ctrl: &crate::shell::QaWindowController,
    min_settle: Duration,
    max_wait: Duration,
) -> (i32, i32) {
    glib::timeout_future(min_settle).await;
    let deadline = Instant::now() + max_wait;
    loop {
        let alloc = ctrl.active_allocation();
        if (alloc.0 > 0 && alloc.1 > 0) || Instant::now() >= deadline {
            return alloc;
        }
        glib::timeout_future(Duration::from_millis(25)).await;
    }
}

fn find_column_view_selection(root: &gtk4::Widget) -> Option<gtk4::SingleSelection> {
    let mut stack = vec![root.clone()];
    while let Some(w) = stack.pop() {
        if let Some(cv) = w.downcast_ref::<gtk4::ColumnView>() {
            if let Some(sel) = cv.model().and_downcast::<gtk4::SingleSelection>() {
                return Some(sel);
            }
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            stack.push(c);
        }
    }
    None
}

async fn exercise_table_selection_and_rebuild(page_widget: &gtk4::Widget, wait_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(800);
    let sel = loop {
        if let Some(s) = find_column_view_selection(page_widget) {
            if s.n_items() > 0 {
                break Some(s);
            }
        }
        if Instant::now() >= deadline {
            break None;
        }
        glib::timeout_future(Duration::from_millis(50)).await;
    };
    if let Some(sel) = sel {
        let idx = if sel.n_items() > 1 { 1 } else { 0 };
        sel.set_selected(idx);
    }
    glib::timeout_future(Duration::from_millis(wait_ms)).await;
}

async fn run_audit(
    ctrl: &crate::shell::QaWindowController,
    renderer: &str,
    text_scale: Option<f64>,
    scenario: &str,
    report_path: Option<&Path>,
) -> bool {
    if scenario == "populated" {
        glib::timeout_future(Duration::from_millis(900)).await;
    }
    let settings = gtk4::Settings::default();
    let orig_dpi = settings.as_ref().map(|s| s.gtk_xft_dpi());
    let viewports: Vec<(i32, i32, f64)> = match text_scale {
        Some(s) => {
            let clamped = s.clamp(0.75, 2.0);
            vec![
                (1280, 800, clamped),
                (700, 700, clamped),
                (420, 640, clamped),
                (390, 700, clamped),
            ]
        }
        None => vec![
            (1280, 800, 1.0),
            (700, 700, 1.0),
            (420, 640, 1.0),
            (390, 700, 1.0),
            (390, 700, 1.25),
        ],
    };

    let mut results = Vec::new();
    for (w, h, scale) in viewports {
        if let Some(ref s) = settings {
            s.set_gtk_xft_dpi((96.0 * 1024.0 * scale).round() as i32);
        }
        ctrl.resize(w, h);
        let _ =
            wait_for_allocation(ctrl, Duration::from_millis(120), Duration::from_millis(500)).await;
        for entry in &NAV_ENTRIES {
            ctrl.navigate(entry.key);
            let (mut aw, mut ah) =
                wait_for_allocation(ctrl, Duration::from_millis(45), Duration::from_millis(400))
                    .await;
            let active_w = ctrl.active_widget();
            if w == 1280 && (scale - 1.0).abs() < 0.01 {
                if let Some(ref widget) = active_w {
                    if entry.key == "processes" {
                        exercise_table_selection_and_rebuild(widget, 1600).await;
                        (aw, ah) = ctrl.active_allocation();
                    } else if entry.key == "services" {
                        exercise_table_selection_and_rebuild(widget, 400).await;
                        (aw, ah) = ctrl.active_allocation();
                    }
                }
            }
            if active_w.as_ref().is_some_and(gtk4::Widget::should_layout) {
                glib::timeout_future(Duration::from_millis(25)).await;
                (aw, ah) = ctrl.active_allocation();
            }
            let (ww, _) = ctrl.window_size();
            let overflow_x = aw > ww.max(w) + 8 || ww > w + 8;
            let findings = active_w
                .map(|widget| inspect_page_layout(&widget))
                .unwrap_or_default();
            let ok = aw > 0
                && ah > 0
                && !overflow_x
                && findings.collisions.is_empty()
                && findings.hscroll_overflows.is_empty()
                && findings.missing_a11y.is_empty();
            let mut notes = Vec::new();
            if aw <= 0 || ah <= 0 || overflow_x {
                notes.push(format!("alloc=({aw},{ah}) win_w={ww}"));
            }
            if !findings.collisions.is_empty() {
                notes.push(format!("collisions: {}", findings.collisions.join("; ")));
            }
            if !findings.hscroll_overflows.is_empty() {
                notes.push(format!(
                    "hscroll: {}",
                    findings.hscroll_overflows.join("; ")
                ));
            }
            if !findings.missing_a11y.is_empty() {
                notes.push(format!("a11y: {}", findings.missing_a11y.join("; ")));
            }
            results.push(AuditPageResult {
                key: entry.key.into(),
                width: w,
                height: h,
                allocated_w: aw,
                allocated_h: ah,
                overflow_x,
                ok,
                note: notes.join(" | "),
                text_scale: scale,
                scenario: scenario.to_string(),
                collisions: findings.collisions,
                hscroll_overflows: findings.hscroll_overflows,
                missing_a11y: findings.missing_a11y,
            });
        }
        ctrl.force_park_inactive();
    }

    if let (Some(s), Some(dpi)) = (settings, orig_dpi) {
        s.set_gtk_xft_dpi(dpi);
    }

    let mem = read_self_memory();
    let nv = read_self_nvidia_maps();
    let dgpu = read_dgpu_power_states();
    let passed = results.iter().all(|r| r.ok) && nv.is_empty();
    let report = QaAuditReport {
        passed,
        renderer: renderer.to_string(),
        pages_checked: results.len(),
        scenario: scenario.to_string(),
        results,
        memory: mem,
        nvidia_mappings: nv,
        dgpu_power_states: dgpu,
    };
    if let Ok(json) = serde_json::to_string_pretty(&report) {
        println!("{json}");
    }
    if let Some(p) = report_path {
        let _ = fs::write(p, format_qa_markdown(Some(&report), None));
    }
    passed
}

async fn run_measure(
    ctrl: &crate::shell::QaWindowController,
    renderer: &str,
    report_path: Option<&Path>,
) -> bool {
    for entry in &NAV_ENTRIES {
        ctrl.navigate(entry.key);
        glib::timeout_future(Duration::from_millis(45)).await;
    }
    ctrl.navigate("dashboard");
    ctrl.force_park_inactive();
    glib::timeout_future(Duration::from_millis(250)).await;
    asusius_sys::mem::trim_heap();
    glib::timeout_future(Duration::from_millis(50)).await;

    let mem = read_self_memory();
    let nv = read_self_nvidia_maps();
    let dgpu = read_dgpu_power_states();
    let sample = SoakSample {
        sweep: 1,
        elapsed_s: 0.0,
        rss_mib: mem.rss_mib(),
        pss_mib: mem.pss_mib(),
        pss_anon_mib: mem.pss_anon_mib(),
        swap_pss_mib: mem.swap_pss_mib(),
        live_pages: ctrl.live_page_count(),
    };
    let report = evaluate_soak(renderer, &[sample], &nv, &dgpu, &SoakThresholds::default());
    if let Ok(json) = serde_json::to_string_pretty(&report) {
        println!("{json}");
    }
    if let Some(p) = report_path {
        let _ = fs::write(p, format_qa_markdown(None, Some(&report)));
    }
    report.passed
}

async fn run_soak(
    ctrl: &crate::shell::QaWindowController,
    renderer: &str,
    sweeps: usize,
    duration_secs: Option<u64>,
    report_path: Option<&Path>,
) -> bool {
    let start = Instant::now();
    let mut samples = Vec::new();
    let max_sweeps = if duration_secs.is_some() {
        usize::MAX
    } else {
        sweeps.max(2)
    };
    let mut sweep = 0usize;

    while sweep < max_sweeps {
        sweep += 1;
        for entry in &NAV_ENTRIES {
            ctrl.navigate(entry.key);
            glib::timeout_future(Duration::from_millis(35)).await;
        }
        ctrl.navigate("dashboard");
        ctrl.force_park_inactive();
        glib::timeout_future(Duration::from_millis(150)).await;
        asusius_sys::mem::trim_heap();
        glib::timeout_future(Duration::from_millis(30)).await;

        let mem = read_self_memory();
        samples.push(SoakSample {
            sweep,
            elapsed_s: start.elapsed().as_secs_f64(),
            rss_mib: mem.rss_mib(),
            pss_mib: mem.pss_mib(),
            pss_anon_mib: mem.pss_anon_mib(),
            swap_pss_mib: mem.swap_pss_mib(),
            live_pages: ctrl.live_page_count(),
        });

        if let Some(secs) = duration_secs {
            if start.elapsed() >= Duration::from_secs(secs) && sweep >= 2 {
                break;
            }
        }
    }

    let nv = read_self_nvidia_maps();
    let dgpu = read_dgpu_power_states();
    let report = evaluate_soak(renderer, &samples, &nv, &dgpu, &SoakThresholds::default());
    if let Ok(json) = serde_json::to_string_pretty(&report) {
        println!("{json}");
    }
    if let Some(p) = report_path {
        let _ = fs::write(p, format_qa_markdown(None, Some(&report)));
    }
    report.passed
}

fn capture_window_png(win: &adw::ApplicationWindow, path: &Path) -> Result<(), String> {
    let w = win.width().max(1);
    let h = win.height().max(1);
    let paintable = gtk4::WidgetPaintable::new(Some(win));
    let snapshot = gtk4::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(w), f64::from(h));
    let node = snapshot
        .to_node()
        .ok_or_else(|| "snapshot produced empty render node".to_string())?;
    let renderer = win
        .renderer()
        .ok_or_else(|| "window has no realized GSK renderer".to_string())?;
    let bounds = gtk4::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
    let tex = renderer.render_texture(&node, Some(&bounds));
    tex.save_to_png(path)
        .map_err(|e| format!("save_to_png failed: {e}"))
}

async fn capture_window_png_retry(
    ctrl: &crate::shell::QaWindowController,
    path: &Path,
) -> Result<(), String> {
    let mut last_err = String::new();
    for attempt in 0..4 {
        if attempt > 0 {
            ctrl.window().queue_draw();
            glib::timeout_future(Duration::from_millis(80)).await;
        }
        match capture_window_png(ctrl.window(), path) {
            Ok(()) => return Ok(()),
            Err(e) if e.contains("snapshot produced empty render node") && attempt < 3 => {
                last_err = e;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err)
}

async fn settle_frames(ctrl: &crate::shell::QaWindowController, wait_ms: u64) {
    ctrl.window().queue_draw();
    let _ = wait_for_allocation(ctrl, Duration::from_millis(wait_ms), Duration::from_secs(2)).await;
    glib::timeout_future(Duration::from_millis(60)).await;
}

fn find_scrolled_window(root: &gtk4::Widget) -> Option<gtk4::ScrolledWindow> {
    let mut stack = vec![root.clone()];
    while let Some(w) = stack.pop() {
        if let Ok(sw) = w.clone().downcast::<gtk4::ScrolledWindow>() {
            return Some(sw);
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            stack.push(c);
        }
    }
    None
}

fn find_expander_row(root: &gtk4::Widget, needle_lower: &str) -> Option<adw::ExpanderRow> {
    let mut stack = vec![root.clone()];
    while let Some(w) = stack.pop() {
        if let Ok(exp) = w.clone().downcast::<adw::ExpanderRow>() {
            if exp.title().to_ascii_lowercase().contains(needle_lower) {
                return Some(exp);
            }
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            stack.push(c);
        }
    }
    None
}

async fn run_screenshots(ctrl: &crate::shell::QaWindowController, out_dir: &Path) -> bool {
    if let Err(e) = fs::create_dir_all(out_dir) {
        eprintln!(
            "Failed to create screenshot directory {}: {e}",
            out_dir.display()
        );
        return false;
    }

    let mut ok = true;
    // Allow background telemetry sampler to populate curves before capturing pages
    // (default 1200ms in CI; set ASUSIUS_QA_WARMUP_SECS=1..60 for fuller screenshot trends).
    let warmup_ms = std::env::var("ASUSIUS_QA_WARMUP_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(1, 60) * 1000)
        .unwrap_or(1200);
    glib::timeout_future(Duration::from_millis(warmup_ms)).await;

    let sm = adw::StyleManager::default();
    sm.set_color_scheme(adw::ColorScheme::ForceDark);
    ctrl.resize(1280, 800);
    settle_frames(ctrl, 160).await;

    for (idx, entry) in NAV_ENTRIES.iter().enumerate() {
        ctrl.navigate(entry.key);
        let settle_ms = match entry.key {
            "processes" | "services" | "about" => 600,
            _ => 180,
        };
        settle_frames(ctrl, settle_ms).await;
        let p = out_dir.join(format!("dark-{:02}-{}.png", idx + 1, entry.key));
        if let Err(e) = capture_window_png_retry(ctrl, &p).await {
            eprintln!("Screenshot failed {}: {e}", p.display());
            ok = false;
        }
        if entry.key == "performance" {
            if let Some(root) = ctrl.active_widget() {
                if let Some(exp) = find_expander_row(&root, "firmware controls") {
                    exp.set_expanded(true);
                    settle_frames(ctrl, 160).await;
                    let sw = find_scrolled_window(&root);
                    let orig = sw.as_ref().map(|s| s.vadjustment().value()).unwrap_or(0.0);
                    if let Some(ref s) = sw {
                        let vadj = s.vadjustment();
                        vadj.set_value((vadj.upper() - vadj.page_size()).max(0.0));
                    }
                    settle_frames(ctrl, 220).await;
                    let ap = out_dir.join(format!("dark-{:02}-performance-armoury.png", idx + 1));
                    if let Err(e) = capture_window_png_retry(ctrl, &ap).await {
                        eprintln!("Screenshot failed {}: {e}", ap.display());
                        ok = false;
                    }
                    if let Some(ref s) = sw {
                        s.vadjustment().set_value(orig);
                    }
                    exp.set_expanded(false);
                    settle_frames(ctrl, 80).await;
                }
            }
        } else if entry.key == "keyboard" {
            if let Some(root) = ctrl.active_widget() {
                if let Some(sw) = find_scrolled_window(&root) {
                    let vadj = sw.vadjustment();
                    let orig = vadj.value();
                    vadj.set_value((vadj.upper() - vadj.page_size()).max(0.0));
                    settle_frames(ctrl, 220).await;
                    let kp = out_dir.join(format!("dark-{:02}-keyboard-idle.png", idx + 1));
                    if let Err(e) = capture_window_png_retry(ctrl, &kp).await {
                        eprintln!("Screenshot failed {}: {e}", kp.display());
                        ok = false;
                    }
                    vadj.set_value(orig);
                    settle_frames(ctrl, 80).await;
                }
            }
        }
    }

    let key_pages = [
        "dashboard",
        "processes",
        "memory",
        "keyboard",
        "updates",
        "storage",
        "battery",
    ];
    let light_pages = [
        "dashboard",
        "performance",
        "processes",
        "memory",
        "fans",
        "keyboard",
        "services",
        "updates",
        "storage",
        "battery",
    ];

    sm.set_color_scheme(adw::ColorScheme::ForceLight);
    ctrl.resize(1280, 800);
    settle_frames(ctrl, 160).await;
    for key in light_pages {
        ctrl.navigate(key);
        let settle_ms = if matches!(key, "processes" | "services") {
            350
        } else {
            160
        };
        settle_frames(ctrl, settle_ms).await;
        let p = out_dir.join(format!("light-{key}.png"));
        if let Err(e) = capture_window_png_retry(ctrl, &p).await {
            eprintln!("Screenshot failed {}: {e}", p.display());
            ok = false;
        }
    }

    sm.set_color_scheme(adw::ColorScheme::ForceDark);
    ctrl.resize(390, 700);
    settle_frames(ctrl, 200).await;
    for key in key_pages {
        ctrl.navigate(key);
        settle_frames(ctrl, if key == "processes" { 320 } else { 180 }).await;
        let p = out_dir.join(format!("narrow-{key}.png"));
        if let Err(e) = capture_window_png_retry(ctrl, &p).await {
            eprintln!("Screenshot failed {}: {e}", p.display());
            ok = false;
        }
    }

    ok
}
