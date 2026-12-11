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
    /// Strict defaults for a solitary `N=1` headless Mutter session where GTK4,
    /// Libadwaita, librsvg, and font mappings contribute a ~25 MiB `Pss_File` floor.
    fn default() -> Self {
        Self {
            max_rss_mib: 78.0,
            max_pss_mib: 48.0,
            max_pss_anon_mib: 24.0,
            max_swap_pss_mib: 0.5,
            max_drift_mib: 5.0,
            allow_nvidia_maps: false,
        }
    }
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QaAuditReport {
    pub passed: bool,
    pub renderer: String,
    pub pages_checked: usize,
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
            "- Renderer: `{}` | Checks: `{}` | RSS: `{:.2} MiB` | PSS: `{:.2} MiB` | Pss_Anon: `{:.2} MiB` | SwapPss: `{:.2} MiB` | NVIDIA maps: `{}`",
            a.renderer,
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
            lines.push("- All 21 pages allocated cleanly across responsive widths.\n".into());
        } else {
            for f in fails {
                lines.push(format!(
                    "- FAIL `{}` ({}x{}): alloc={}x{} note={}",
                    f.key, f.width, f.height, f.allocated_w, f.allocated_h, f.note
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
    Audit,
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
                QaRunMode::Audit => run_audit(&ctrl, &rend_c, rep_c.as_deref()).await,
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

async fn run_audit(
    ctrl: &crate::shell::QaWindowController,
    renderer: &str,
    report_path: Option<&Path>,
) -> bool {
    let mut results = Vec::new();
    for (w, h) in [(1280, 800), (700, 700), (420, 640)] {
        ctrl.resize(w, h);
        let _ =
            wait_for_allocation(ctrl, Duration::from_millis(120), Duration::from_millis(500)).await;
        for entry in &NAV_ENTRIES {
            ctrl.navigate(entry.key);
            let (aw, ah) =
                wait_for_allocation(ctrl, Duration::from_millis(45), Duration::from_millis(400))
                    .await;
            let (ww, _) = ctrl.window_size();
            let overflow_x = aw > ww.max(w) + 8;
            let ok = aw > 0 && ah > 0 && !overflow_x;
            results.push(AuditPageResult {
                key: entry.key.into(),
                width: w,
                height: h,
                allocated_w: aw,
                allocated_h: ah,
                overflow_x,
                ok,
                note: if ok {
                    String::new()
                } else {
                    format!("alloc=({aw},{ah}) win_w={ww}")
                },
            });
        }
        ctrl.force_park_inactive();
    }

    let mem = read_self_memory();
    let nv = read_self_nvidia_maps();
    let dgpu = read_dgpu_power_states();
    let passed = results.iter().all(|r| r.ok) && nv.is_empty();
    let report = QaAuditReport {
        passed,
        renderer: renderer.to_string(),
        pages_checked: results.len(),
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

async fn run_screenshots(ctrl: &crate::shell::QaWindowController, out_dir: &Path) -> bool {
    if let Err(e) = fs::create_dir_all(out_dir) {
        eprintln!(
            "Failed to create screenshot directory {}: {e}",
            out_dir.display()
        );
        return false;
    }

    let mut ok = true;
    // Allow background telemetry sampler 1.2s so live Monitor pages show non-empty curves
    glib::timeout_future(Duration::from_millis(1200)).await;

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

    sm.set_color_scheme(adw::ColorScheme::ForceLight);
    ctrl.resize(1280, 800);
    settle_frames(ctrl, 160).await;
    for key in key_pages {
        ctrl.navigate(key);
        settle_frames(ctrl, if key == "processes" { 300 } else { 160 }).await;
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
