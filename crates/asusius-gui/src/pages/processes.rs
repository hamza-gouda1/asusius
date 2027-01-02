// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Processes monitor page: tree-grouped Apps & flat Processes `ColumnView`,
//! desktop icon/name resolution, live column totals, safe SIGTERM/SIGKILL with
//! 3 s Force-Stop follow-up, and live 2 s `ProcessInspector` dialog.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use asusius_sys::procs::{inspect_process, ProcEntry, ProcessDetails};
use asusius_sys::sampler::{group_apps, AppMemoryRow};
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{a11y_name, confirm_dialog, esc, PageContext};
use crate::runtime::{validate_signal_target, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::theme::APP_ID;
use crate::viewmodels::{fmt_bytes, fmt_duration, fmt_rate_bps};

const INSPECT_MS: u64 = 2000;
const SECTION_APPS: &str = "__section_apps__";
const SECTION_PROCS: &str = "__section_procs__";
const SYSTEM_KEY: &str = "__system__";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcSortCol {
    Cpu,
    Memory,
    Swap,
    Io,
    Name,
    Pid,
}

impl ProcSortCol {
    pub const ALL: [Self; 6] = [
        Self::Cpu,
        Self::Memory,
        Self::Swap,
        Self::Io,
        Self::Name,
        Self::Pid,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU %",
            Self::Memory => "Memory",
            Self::Swap => "Swap",
            Self::Io => "Disk I/O",
            Self::Name => "Name",
            Self::Pid => "PID",
        }
    }
}

pub fn filter_and_sort_procs<'a>(
    procs: &'a [ProcEntry],
    query: &str,
    sort: ProcSortCol,
    include_kthreads: bool,
    limit: usize,
) -> Vec<&'a ProcEntry> {
    let q = query.trim().to_ascii_lowercase();
    let mut out: Vec<&'a ProcEntry> = procs
        .iter()
        .filter(|p| include_kthreads || !p.kthread)
        .filter(|p| {
            q.is_empty()
                || p.name.to_ascii_lowercase().contains(&q)
                || p.cmdline.to_ascii_lowercase().contains(&q)
                || p.pid.to_string().contains(&q)
                || p.app
                    .as_deref()
                    .is_some_and(|a| a.to_ascii_lowercase().contains(&q))
        })
        .collect();

    out.sort_by(|a, b| match sort {
        ProcSortCol::Cpu => b
            .cpu_pct
            .partial_cmp(&a.cpu_pct)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.rss_bytes.cmp(&a.rss_bytes)),
        ProcSortCol::Memory => b.rss_bytes.cmp(&a.rss_bytes),
        ProcSortCol::Swap => b.swap_bytes.unwrap_or(0).cmp(&a.swap_bytes.unwrap_or(0)),
        ProcSortCol::Io => (b.io_read_bytes.unwrap_or(0) + b.io_write_bytes.unwrap_or(0))
            .cmp(&(a.io_read_bytes.unwrap_or(0) + a.io_write_bytes.unwrap_or(0))),
        ProcSortCol::Name => a
            .name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase()),
        ProcSortCol::Pid => a.pid.cmp(&b.pid),
    });
    out.truncate(limit);
    out
}

pub fn filter_and_sort_apps<'a>(
    apps: &'a [AppMemoryRow],
    query: &str,
    sort: ProcSortCol,
    limit: usize,
) -> Vec<&'a AppMemoryRow> {
    let q = query.trim().to_ascii_lowercase();
    let mut out: Vec<&'a AppMemoryRow> = apps
        .iter()
        .filter(|a| q.is_empty() || a.app_id.to_ascii_lowercase().contains(&q))
        .collect();

    out.sort_by(|a, b| match sort {
        ProcSortCol::Memory | ProcSortCol::Cpu | ProcSortCol::Io => b.size_bytes.cmp(&a.size_bytes),
        ProcSortCol::Swap => b
            .growth_bytes
            .unwrap_or(0)
            .cmp(&a.growth_bytes.unwrap_or(0)),
        ProcSortCol::Name => a
            .app_id
            .to_ascii_lowercase()
            .cmp(&b.app_id.to_ascii_lowercase()),
        ProcSortCol::Pid => b.proc_count.cmp(&a.proc_count),
    });
    out.truncate(limit);
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ColKey {
    Name,
    Pid,
    Cpu,
    Mem,
    Swap,
    Disk,
    Gpu,
    Vram,
}

impl ColKey {
    const ALL: [(Self, &'static str, &'static str, i32, Option<&'static str>); 8] = [
        (Self::Name, "name", "Name", 0, None),
        (Self::Pid, "pid", "PID", 6, None),
        (
            Self::Cpu,
            "cpu",
            "CPU",
            6,
            Some("Share of the whole processor (all logical CPUs = 100 %)"),
        ),
        (
            Self::Mem,
            "mem",
            "Memory",
            8,
            Some("Private memory: resident minus shared pages (statm)"),
        ),
        (
            Self::Swap,
            "swap",
            "Swap",
            8,
            Some("Swapped-out memory of the process (VmSwap in /proc/PID/status)"),
        ),
        (
            Self::Disk,
            "disk",
            "Drive",
            9,
            Some("Read + write at the storage layer, per second (your processes only)"),
        ),
        (
            Self::Gpu,
            "gpu",
            "GPU",
            5,
            Some("Busiest engine on the iGPU (DRM fdinfo) or dGPU"),
        ),
        (Self::Vram, "vram", "GPU memory", 9, Some("dGPU memory")),
    ];

    fn id(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(k, _, _, _, _)| *k == self)
            .map(|(_, id, _, _, _)| *id)
            .unwrap_or("cpu")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Section,
    App,
    Proc,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum RowKey {
    Section(&'static str),
    App(String),
    Proc(u32, u64),
}

struct ProcRowData {
    key: RowKey,
    expand_key: String,
    kind: RowKind,
    name: String,
    icon: Option<gio::Icon>,
    pid: Option<u32>,
    ppid: u32,
    start: Option<u64>,
    uid: Option<u32>,
    mixed_uids: bool,
    cmd: String,
    unit: Option<String>,
    cpu: Option<f64>,
    mem: u64,
    swap: Option<u64>,
    disk_bps: Option<f64>,
    disk_bytes_fallback: u64,
    gpu: Option<f64>,
    vram: u64,
    count: usize,
    children: Option<gio::ListStore>,
    child_ids: Vec<(u32, u64)>,
    targets: Vec<(u32, u64, Option<u32>)>,
    cells: HashMap<&'static str, glib::WeakRef<gtk4::Label>>,
    icon_img: Option<glib::WeakRef<gtk4::Image>>,
}

impl ProcRowData {
    fn new(key: RowKey, expand_key: String, kind: RowKind) -> Self {
        Self {
            key,
            expand_key,
            kind,
            name: String::new(),
            icon: None,
            pid: None,
            ppid: 0,
            start: None,
            uid: None,
            mixed_uids: false,
            cmd: String::new(),
            unit: None,
            cpu: None,
            mem: 0,
            swap: None,
            disk_bps: None,
            disk_bytes_fallback: 0,
            gpu: None,
            vram: 0,
            count: 1,
            children: (kind != RowKind::Proc).then(gio::ListStore::new::<glib::BoxedAnyObject>),
            child_ids: Vec::new(),
            targets: Vec::new(),
            cells: HashMap::new(),
            icon_img: None,
        }
    }

    fn text(&self, col: ColKey) -> String {
        if col == ColKey::Name {
            return if self.kind == RowKind::App && self.count > 1 {
                format!("{}  ({})", self.name, self.count)
            } else {
                self.name.clone()
            };
        }
        if self.kind == RowKind::Section {
            return String::new();
        }
        match col {
            ColKey::Name => String::new(),
            ColKey::Pid => self.pid.map(|p| p.to_string()).unwrap_or_default(),
            ColKey::Cpu => self
                .cpu
                .map(|c| format!("{c:.1}%"))
                .unwrap_or_else(|| "–".into()),
            ColKey::Mem => {
                if self.mem > 0 {
                    fmt_bytes(self.mem)
                } else {
                    "–".into()
                }
            }
            ColKey::Swap => self.swap.map(fmt_bytes).unwrap_or_else(|| "–".into()),
            ColKey::Disk => self
                .disk_bps
                .map(fmt_rate_bps)
                .unwrap_or_else(|| "–".into()),
            ColKey::Gpu => self
                .gpu
                .filter(|g| *g > 0.0)
                .map(|g| format!("{g:.0}%"))
                .unwrap_or_default(),
            ColKey::Vram => {
                if self.vram > 0 {
                    fmt_bytes(self.vram)
                } else {
                    String::new()
                }
            }
        }
    }
}

type SharedRow = Rc<RefCell<ProcRowData>>;

fn cmp_row(a: &SharedRow, b: &SharedRow, col: ColKey, desc: bool) -> std::cmp::Ordering {
    let ra = a.borrow();
    let rb = b.borrow();
    let ord = match col {
        ColKey::Name => ra
            .name
            .to_ascii_lowercase()
            .cmp(&rb.name.to_ascii_lowercase()),
        ColKey::Pid => ra.pid.unwrap_or(0).cmp(&rb.pid.unwrap_or(0)),
        ColKey::Cpu => ra
            .cpu
            .unwrap_or(0.0)
            .partial_cmp(&rb.cpu.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal),
        ColKey::Mem => ra.mem.cmp(&rb.mem),
        ColKey::Swap => ra.swap.unwrap_or(0).cmp(&rb.swap.unwrap_or(0)),
        ColKey::Disk => ra
            .disk_bps
            .unwrap_or(0.0)
            .partial_cmp(&rb.disk_bps.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| ra.disk_bytes_fallback.cmp(&rb.disk_bytes_fallback)),
        ColKey::Gpu => ra
            .gpu
            .unwrap_or(0.0)
            .partial_cmp(&rb.gpu.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal),
        ColKey::Vram => ra.vram.cmp(&rb.vram),
    };
    if desc {
        ord.reverse()
    } else {
        ord
    }
}

fn totals_for(procs: &[&ProcEntry]) -> HashMap<ColKey, String> {
    let mut out = HashMap::new();
    if procs.is_empty() {
        for col in [
            ColKey::Cpu,
            ColKey::Mem,
            ColKey::Swap,
            ColKey::Disk,
            ColKey::Gpu,
            ColKey::Vram,
        ] {
            out.insert(col, "–".into());
        }
        return out;
    }
    let cpu_sum: f64 = procs.iter().map(|p| p.cpu_pct).sum();
    out.insert(ColKey::Cpu, format!("{cpu_sum:.1}%"));

    let mem_sum: u64 = procs.iter().map(|p| p.private_bytes).sum();
    out.insert(ColKey::Mem, fmt_bytes(mem_sum));

    let swaps: Vec<u64> = procs.iter().filter_map(|p| p.swap_bytes).collect();
    out.insert(
        ColKey::Swap,
        if swaps.is_empty() {
            "–".into()
        } else {
            fmt_bytes(swaps.into_iter().sum())
        },
    );

    let disk_vals: Vec<f64> = procs
        .iter()
        .filter_map(|p| match (p.io_read_bps, p.io_write_bps) {
            (Some(r), Some(w)) => Some(r + w),
            (Some(r), None) => Some(r),
            (None, Some(w)) => Some(w),
            (None, None) => None,
        })
        .collect();
    out.insert(
        ColKey::Disk,
        if disk_vals.is_empty() {
            "–".into()
        } else {
            fmt_rate_bps(disk_vals.into_iter().sum())
        },
    );

    let gpus: Vec<f64> = procs.iter().filter_map(|p| p.gpu_util_pct).collect();
    out.insert(
        ColKey::Gpu,
        if gpus.is_empty() {
            "–".into()
        } else {
            format!("{:.0}%", gpus.into_iter().sum::<f64>().min(100.0))
        },
    );

    let vrams: Vec<u64> = procs.iter().filter_map(|p| p.gpu_mem_bytes).collect();
    out.insert(
        ColKey::Vram,
        if vrams.is_empty() {
            "–".into()
        } else {
            fmt_bytes(vrams.into_iter().sum())
        },
    );
    out
}

fn has_column_title_ancestor(w: &gtk4::Widget) -> bool {
    let mut cur = w.parent();
    while let Some(p) = cur {
        if p.type_().name() == "GtkColumnViewTitle" {
            return true;
        }
        cur = p.parent();
    }
    false
}

// -- ProcessInspector dialog --------------------------------------------------------------

const INFO_ROWS: [(&str, &str); 10] = [
    ("name", "Name"),
    ("pid", "PID"),
    ("ppid", "Parent PID"),
    ("user", "User"),
    ("state", "State"),
    ("threads", "Threads"),
    ("uptime", "Uptime"),
    ("nice", "Nice"),
    ("unit", "Unit"),
    ("cgroup", "Cgroup"),
];

const MEMORY_ROWS: [(&str, &str); 5] = [
    ("rss", "Resident"),
    ("hwm", "Peak"),
    ("private", "Private"),
    ("shared", "Shared"),
    ("swap", "Swap"),
];

struct InspectorState {
    dialog: adw::Dialog,
    pid: u32,
    start: u64,
    ppid: u32,
    unit: Option<String>,
    row_uid: Option<u32>,
    gone: bool,
    stack: gtk4::Stack,
    main_page: adw::PreferencesPage,
    status_page: adw::StatusPage,
    vals: HashMap<&'static str, gtk4::Label>,
    cmd_row: adw::ActionRow,
    copy_btn: gtk4::Button,
    spin: adw::SpinRow,
    apply_btn: gtk4::Button,
    stop_btn: gtk4::Button,
    force_btn: gtk4::Button,
    last_nice: Option<i32>,
    cmdline_full: String,
    pending_nice: Option<i32>,
}

fn make_value_row(caption: &str, key: &'static str) -> (adw::ActionRow, gtk4::Label) {
    let row = adw::ActionRow::new();
    row.set_title(&esc(caption));
    let val = gtk4::Label::new(Some("–"));
    val.add_css_class("numeric");
    val.set_valign(gtk4::Align::Center);
    val.set_selectable(true);
    val.set_max_width_chars(26);
    val.set_ellipsize(if key == "cgroup" {
        gtk4::pango::EllipsizeMode::Start
    } else {
        gtk4::pango::EllipsizeMode::End
    });
    row.add_suffix(&val);
    (row, val)
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.is_empty()
                || a.chars().any(|c| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            '"' | '\''
                                | '\\'
                                | '$'
                                | '`'
                                | '!'
                                | '*'
                                | '?'
                                | '['
                                | ']'
                                | '('
                                | ')'
                                | '{'
                                | '}'
                                | '<'
                                | '>'
                                | '&'
                                | '|'
                                | ';'
                        )
                })
            {
                format!("'{}'", a.replace('\'', "'\"'\"'"))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl InspectorState {
    fn set_val(&self, key: &str, text: &str) {
        if let Some(lab) = self.vals.get(key) {
            if lab.text() != text {
                lab.set_text(text);
            }
            lab.set_tooltip_text(Some(text));
        }
    }

    fn mark_gone(&mut self, reused: bool) {
        self.gone = true;
        self.status_page.set_title(if reused {
            "The PID now belongs to a different process"
        } else {
            "The process has exited"
        });
        self.stack.set_visible_child(&self.status_page);
        self.stop_btn.set_sensitive(false);
        self.force_btn.set_sensitive(false);
        self.apply_btn.set_sensitive(false);
        self.spin.set_sensitive(false);
        self.copy_btn.set_sensitive(false);
    }

    fn apply_details(&mut self, d: &ProcessDetails, own_pid: u32, own_uid: u32) {
        if self.gone {
            return;
        }
        if !d.alive || d.reused {
            self.mark_gone(d.reused);
            return;
        }
        self.stack.set_visible_child(&self.main_page);

        self.set_val("name", if d.name.is_empty() { "–" } else { &d.name });
        self.set_val("pid", &d.pid.to_string());
        self.set_val("ppid", &self.ppid.to_string());
        self.set_val("user", &d.username);
        self.set_val("state", &d.state.to_string());
        self.set_val("threads", &d.threads.to_string());
        self.set_val("uptime", &fmt_duration(d.uptime_s));
        self.set_val("nice", &d.nice.to_string());
        self.set_val("unit", self.unit.as_deref().unwrap_or("–"));
        self.set_val(
            "cgroup",
            d.cgroup.as_deref().filter(|s| !s.is_empty()).unwrap_or("–"),
        );

        self.set_val("rss", &fmt_bytes(d.rss_bytes));
        self.set_val(
            "hwm",
            &d.vm_hwm_bytes.map(fmt_bytes).unwrap_or_else(|| "–".into()),
        );
        self.set_val("private", &fmt_bytes(d.private_bytes));
        self.set_val("shared", &fmt_bytes(d.shared_bytes));
        self.set_val(
            "swap",
            &d.swap_bytes.map(fmt_bytes).unwrap_or_else(|| "–".into()),
        );

        let argv0 = d.cmdline_args.first().map(String::as_str).unwrap_or("–");
        self.cmd_row.set_subtitle(&esc(argv0));
        let argc = d.cmdline_args.len().saturating_sub(1);
        let args_txt = match argc {
            0 => "No arguments".to_string(),
            1 => "1 argument".to_string(),
            n => format!("{n} arguments"),
        };
        self.set_val("args", &args_txt);
        self.cmdline_full = shell_join(&d.cmdline_args);
        self.copy_btn.set_sensitive(!self.cmdline_full.is_empty());

        let controllable =
            self.row_uid == Some(own_uid) && validate_signal_target(self.pid, own_pid).is_ok();
        if controllable {
            self.spin.set_sensitive(true);
            let spin_cur = self.spin.value().round() as i32;
            if self.last_nice.is_none_or(|prev| spin_cur == prev) && spin_cur != d.nice {
                self.spin.set_value(f64::from(d.nice));
            }
            self.apply_btn.set_sensitive(true);
        } else {
            self.spin.set_sensitive(false);
            self.apply_btn.set_sensitive(false);
        }
        self.last_nice = Some(d.nice);
        self.stop_btn.set_sensitive(controllable);
        self.force_btn.set_sensitive(controllable);
    }
}

// -- Page state & builder -----------------------------------------------------------------

struct ProcPageInner {
    ctx: PageContext,
    fake_mode: bool,
    own_pid: u32,
    own_uid: u32,
    shown: bool,
    paused: bool,
    pending_procs: Option<Vec<ProcEntry>>,
    rebuilding: Rc<Cell<bool>>,
    aligned: bool,
    include_kthreads: bool,
    search_text: String,
    last_procs: Vec<ProcEntry>,
    root_store: gio::ListStore,
    sec_apps: SharedRow,
    sec_procs: SharedRow,
    app_rows: HashMap<String, SharedRow>,
    app_proc_rows: HashMap<(u32, u64), SharedRow>,
    flat_rows: HashMap<(u32, u64), SharedRow>,
    expanded: HashMap<String, bool>,
    order_set: bool,
    sec_app_keys: Vec<RowKey>,
    sec_flat_keys: Vec<RowKey>,
    cols: HashMap<ColKey, gtk4::ColumnViewColumn>,
    cv: gtk4::ColumnView,
    tree: gtk4::TreeListModel,
    sel: gtk4::SingleSelection,
    summary: gtk4::Label,
    toolbar: gtk4::Box,
    action_bar: gtk4::Box,
    sel_lbl: gtk4::Label,
    details_btn: gtk4::Button,
    end_btn: gtk4::Button,
    kill_btn: gtk4::Button,
    more_act_btn: gtk4::MenuButton,
    search_entry: gtk4::SearchEntry,
    align_id: Option<glib::SourceId>,
    quit_timer: Option<glib::SourceId>,
    insp_timer: Option<glib::SourceId>,
    inspector: Option<InspectorState>,
}

pub struct ProcessesPage {
    root: gtk4::Box,
    inner: Rc<RefCell<ProcPageInner>>,
}

impl ProcessesPage {
    pub fn new(ctx: PageContext) -> Self {
        let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        outer.set_margin_top(16);
        outer.set_margin_bottom(12);
        outer.set_margin_start(16);
        outer.set_margin_end(16);

        let toolbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let search_entry = gtk4::SearchEntry::new();
        search_entry.set_placeholder_text(Some("Filter by name, command or PID"));
        search_entry.set_width_chars(8);
        search_entry.set_hexpand(true);
        search_entry.set_tooltip_text(Some("Filter by name, command or PID"));
        toolbar.append(&search_entry);

        let tool_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        tool_btns.set_valign(gtk4::Align::Center);
        tool_btns.set_halign(gtk4::Align::End);

        let pause_btn = gtk4::ToggleButton::new();
        pause_btn.add_css_class("flat");
        let pause_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let pause_ico = gtk4::Image::from_icon_name("media-playback-pause-symbolic");
        let pause_lbl = gtk4::Label::new(Some("Pause"));
        pause_box.append(&pause_ico);
        pause_box.append(&pause_lbl);
        pause_btn.set_child(Some(&pause_box));
        pause_btn.set_tooltip_text(Some("Pause live process list updates"));
        a11y_name(&pause_btn, "Pause process updates");
        tool_btns.append(&pause_btn);

        let opts_pop = gtk4::Popover::new();
        let opts_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        opts_box.set_margin_top(6);
        opts_box.set_margin_bottom(6);
        opts_box.set_margin_start(6);
        opts_box.set_margin_end(6);
        let kthread_chk = gtk4::CheckButton::with_label("Show kernel threads");
        kthread_chk.add_css_class("tall-check");
        kthread_chk.set_tooltip_text(Some("Show kernel threads in the flat Processes list"));
        let collapse_btn = gtk4::Button::with_label("Collapse all groups");
        collapse_btn.add_css_class("flat");
        collapse_btn.set_halign(gtk4::Align::Start);
        collapse_btn.set_tooltip_text(Some("Collapse both sections and every app group"));
        opts_box.append(&kthread_chk);
        opts_box.append(&collapse_btn);
        opts_pop.set_child(Some(&opts_box));

        let opts_btn = gtk4::MenuButton::new();
        opts_btn.set_icon_name("view-more-symbolic");
        opts_btn.add_css_class("flat");
        opts_btn.set_popover(Some(&opts_pop));
        opts_btn.set_tooltip_text(Some("View options"));
        a11y_name(&opts_btn, "Process view options");
        tool_btns.append(&opts_btn);

        let info_pop = gtk4::Popover::new();
        let note = gtk4::Label::new(Some(
            "CPU is a share of all logical CPUs. Disk I/O is only readable for your own processes. Network use per process needs root (eBPF) and is not shown.",
        ));
        note.add_css_class("monitor-note");
        note.set_xalign(0.0);
        note.set_max_width_chars(36);
        note.set_wrap(true);
        note.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        note.set_margin_top(8);
        note.set_margin_bottom(8);
        note.set_margin_start(10);
        note.set_margin_end(10);
        info_pop.set_child(Some(&note));

        let info_btn = gtk4::MenuButton::new();
        info_btn.set_icon_name("dialog-information-symbolic");
        info_btn.add_css_class("flat");
        info_btn.set_popover(Some(&info_pop));
        info_btn.set_tooltip_text(Some("Measurement notes"));
        a11y_name(&info_btn, "About process measurements");
        tool_btns.append(&info_btn);

        toolbar.append(&tool_btns);
        outer.append(&toolbar);

        let summary = gtk4::Label::new(Some("Reading processes…"));
        summary.add_css_class("section-caption");
        summary.add_css_class("numeric");
        summary.set_xalign(0.0);
        summary.set_hexpand(true);
        summary.set_wrap(true);
        summary.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        outer.append(&summary);

        let sec_apps = Rc::new(RefCell::new(ProcRowData::new(
            RowKey::Section(SECTION_APPS),
            SECTION_APPS.to_string(),
            RowKind::Section,
        )));
        sec_apps.borrow_mut().name = "Apps (0)".into();
        sec_apps.borrow_mut().cmd = "Applications with the processes they started".into();

        let sec_procs = Rc::new(RefCell::new(ProcRowData::new(
            RowKey::Section(SECTION_PROCS),
            SECTION_PROCS.to_string(),
            RowKind::Section,
        )));
        sec_procs.borrow_mut().name = "Processes (0)".into();
        sec_procs.borrow_mut().cmd = "Every running process, one per line".into();

        let root_store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let tree = gtk4::TreeListModel::new(root_store.clone(), false, false, |obj| {
            let boxed = obj.downcast_ref::<glib::BoxedAnyObject>()?;
            let row = boxed.borrow::<SharedRow>();
            let r = row.borrow();
            r.children
                .as_ref()
                .map(|s| s.clone().upcast::<gio::ListModel>())
        });

        let sel = gtk4::SingleSelection::new(Some(tree.clone()));
        sel.set_autoselect(false);
        sel.set_can_unselect(true);

        let cv = gtk4::ColumnView::new(Some(sel.clone()));
        cv.set_show_row_separators(false);
        cv.set_reorderable(false);
        cv.add_css_class("proc-table");

        let mut cols = HashMap::new();
        for (ckey, _id, title, chars, _tip) in ColKey::ALL {
            let fac = gtk4::SignalListItemFactory::new();
            fac.connect_setup(move |_, obj| {
                let Some(li) = obj.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                if ckey == ColKey::Name {
                    let exp = gtk4::TreeExpander::new();
                    let bx = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                    let img = gtk4::Image::new();
                    img.set_pixel_size(16);
                    let lab = gtk4::Label::new(None);
                    lab.set_xalign(0.0);
                    lab.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                    bx.append(&img);
                    bx.append(&lab);
                    exp.set_child(Some(&bx));
                    li.set_child(Some(&exp));
                } else {
                    let lab = gtk4::Label::new(None);
                    lab.set_xalign(1.0);
                    lab.set_width_chars(chars);
                    lab.add_css_class("numeric");
                    li.set_child(Some(&lab));
                }
            });
            fac.connect_bind(move |_, obj| {
                let Some(li) = obj.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let Some(tree_row) = li.item().and_downcast::<gtk4::TreeListRow>() else {
                    return;
                };
                let Some(boxed) = tree_row.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let row_rc: SharedRow = boxed.borrow::<SharedRow>().clone();
                let txt = row_rc.borrow().text(ckey);

                if ckey == ColKey::Name {
                    let Some(exp) = li.child().and_downcast::<gtk4::TreeExpander>() else {
                        return;
                    };
                    exp.set_list_row(Some(&tree_row));
                    let Some(bx) = exp.child().and_downcast::<gtk4::Box>() else {
                        return;
                    };
                    let img = bx.first_child().and_downcast::<gtk4::Image>();
                    let lab = bx.last_child().and_downcast::<gtk4::Label>();
                    let mut r = row_rc.borrow_mut();
                    if let Some(ref im) = img {
                        if let Some(ref ico) = r.icon {
                            im.set_from_gicon(ico);
                            im.set_visible(true);
                        } else {
                            im.set_icon_name(Some("application-x-executable-symbolic"));
                            im.set_visible(r.kind == RowKind::App);
                        }
                        r.icon_img = Some(im.downgrade());
                    }
                    if let Some(ref lb) = lab {
                        lb.set_label(&txt);
                        r.cells.insert("name", lb.downgrade());
                    }
                    let tip = if r.cmd.is_empty() { txt } else { r.cmd.clone() };
                    exp.set_tooltip_text(Some(&tip));
                } else {
                    let Some(lab) = li.child().and_downcast::<gtk4::Label>() else {
                        return;
                    };
                    lab.set_label(&txt);
                    if is_idle_proc_cell(&txt) {
                        lab.add_css_class("cell-idle");
                    } else {
                        lab.remove_css_class("cell-idle");
                    }
                    row_rc.borrow_mut().cells.insert(ckey.id(), lab.downgrade());
                }
            });
            fac.connect_unbind(move |_, obj| {
                let Some(li) = obj.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let Some(tree_row) = li.item().and_downcast::<gtk4::TreeListRow>() else {
                    return;
                };
                let Some(boxed) = tree_row.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let row_rc: SharedRow = boxed.borrow::<SharedRow>().clone();
                let mut r = row_rc.borrow_mut();
                r.cells.remove(ckey.id());
                if ckey == ColKey::Name {
                    r.icon_img = None;
                    if let Some(exp) = li.child().and_downcast::<gtk4::TreeExpander>() {
                        exp.set_list_row(None::<&gtk4::TreeListRow>);
                    }
                }
            });

            let col = gtk4::ColumnViewColumn::new(Some(title), Some(fac));
            col.set_resizable(true);
            let dummy_sorter = gtk4::CustomSorter::new(|_, _| gtk4::Ordering::Equal);
            col.set_sorter(Some(&dummy_sorter));
            if ckey == ColKey::Name {
                col.set_expand(true);
            }
            cv.append_column(&col);
            cols.insert(ckey, col);
        }
        if let Some(cpu_col) = cols.get(&ColKey::Cpu) {
            cv.sort_by_column(Some(cpu_col), gtk4::SortType::Descending);
        }

        let sw = gtk4::ScrolledWindow::new();
        sw.set_vexpand(true);
        sw.set_overflow(gtk4::Overflow::Hidden);
        sw.set_min_content_width(240);
        sw.set_focusable(false);
        sw.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Automatic);
        sw.add_css_class("proc-frame");
        sw.set_child(Some(&cv));
        outer.append(&sw);

        let action_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        action_bar.add_css_class("updates-action-bar");
        action_bar.set_visible(false);

        let sel_lbl = gtk4::Label::new(None);
        sel_lbl.add_css_class("section-caption");
        sel_lbl.set_xalign(0.0);
        sel_lbl.set_hexpand(true);
        sel_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        sel_lbl.set_valign(gtk4::Align::Center);
        action_bar.append(&sel_lbl);

        let details_btn = gtk4::Button::with_label("Details");
        details_btn.set_sensitive(false);
        details_btn.set_valign(gtk4::Align::Center);
        details_btn.set_tooltip_text(Some("Inspect the selected process"));
        action_bar.append(&details_btn);

        let end_btn = gtk4::Button::with_label("Stop");
        end_btn.set_sensitive(false);
        end_btn.set_valign(gtk4::Align::Center);
        end_btn.set_tooltip_text(Some("Ask the selected app or process to quit (SIGTERM)"));
        action_bar.append(&end_btn);

        let more_pop = gtk4::Popover::new();
        let more_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        more_box.set_margin_top(6);
        more_box.set_margin_bottom(6);
        more_box.set_margin_start(6);
        more_box.set_margin_end(6);
        let kill_btn = gtk4::Button::with_label("Force stop (SIGKILL)");
        kill_btn.add_css_class("destructive-action");
        kill_btn.set_sensitive(false);
        kill_btn.set_tooltip_text(Some("Kill the selected app or process (SIGKILL)"));
        more_box.append(&kill_btn);
        more_pop.set_child(Some(&more_box));

        let more_act_btn = gtk4::MenuButton::new();
        more_act_btn.set_icon_name("view-more-symbolic");
        more_act_btn.add_css_class("flat");
        more_act_btn.set_valign(gtk4::Align::Center);
        more_act_btn.set_popover(Some(&more_pop));
        more_act_btn.set_tooltip_text(Some("More process actions"));
        a11y_name(&more_act_btn, "More process actions");
        action_bar.append(&more_act_btn);
        outer.append(&action_bar);

        let mut expanded = HashMap::new();
        expanded.insert(SECTION_APPS.to_string(), true);
        expanded.insert(SECTION_PROCS.to_string(), false);

        let fake_mode = std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
            || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some();

        let inner = Rc::new(RefCell::new(ProcPageInner {
            ctx,
            fake_mode,
            own_pid: std::process::id(),
            own_uid: rustix::process::getuid().as_raw(),
            shown: false,
            paused: false,
            pending_procs: None,
            rebuilding: Rc::new(Cell::new(false)),
            aligned: false,
            include_kthreads: false,
            search_text: String::new(),
            last_procs: Vec::new(),
            root_store,
            sec_apps,
            sec_procs,
            app_rows: HashMap::new(),
            app_proc_rows: HashMap::new(),
            flat_rows: HashMap::new(),
            expanded,
            order_set: false,
            sec_app_keys: Vec::new(),
            sec_flat_keys: Vec::new(),
            cols,
            cv: cv.clone(),
            tree,
            sel: sel.clone(),
            summary,
            toolbar,
            action_bar,
            sel_lbl,
            details_btn: details_btn.clone(),
            end_btn: end_btn.clone(),
            kill_btn: kill_btn.clone(),
            more_act_btn,
            search_entry: search_entry.clone(),
            align_id: None,
            quit_timer: None,
            insp_timer: None,
            inspector: None,
        }));

        // Signals using weak references
        {
            let w = Rc::downgrade(&inner);
            let p_ico = pause_ico.downgrade();
            let p_lbl = pause_lbl.downgrade();
            pause_btn.connect_toggled(move |b| {
                let Some(rc) = w.upgrade() else { return };
                let paused = b.is_active();
                if let (Some(ico), Some(lbl)) = (p_ico.upgrade(), p_lbl.upgrade()) {
                    if paused {
                        ico.set_icon_name(Some("media-playback-start-symbolic"));
                        lbl.set_text("Resume");
                        b.set_tooltip_text(Some("Resume live process list updates"));
                    } else {
                        ico.set_icon_name(Some("media-playback-pause-symbolic"));
                        lbl.set_text("Pause");
                        b.set_tooltip_text(Some("Pause live process list updates"));
                    }
                }
                let buffered = {
                    let st = &mut *rc.borrow_mut();
                    apply_pause_toggle(
                        &mut st.paused,
                        &mut st.pending_procs,
                        &mut st.last_procs,
                        paused,
                    )
                };
                if buffered {
                    rebuild(&rc, false);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            let pop_w = opts_pop.downgrade();
            collapse_btn.connect_clicked(move |_| {
                if let Some(p) = pop_w.upgrade() {
                    p.popdown();
                }
                if let Some(rc) = w.upgrade() {
                    collapse_all(&rc);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            search_entry.connect_search_changed(move |se| {
                if let Some(rc) = w.upgrade() {
                    rc.borrow_mut().search_text = se.text().to_string();
                    rebuild(&rc, true);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            kthread_chk.connect_toggled(move |cb| {
                if let Some(rc) = w.upgrade() {
                    rc.borrow_mut().include_kthreads = cb.is_active();
                    rebuild(&rc, true);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            if let Some(sorter) = cv.sorter() {
                sorter.connect_changed(move |_, _| {
                    if let Some(rc) = w.upgrade() {
                        rebuild(&rc, true);
                    }
                });
            }
        }
        {
            let w = Rc::downgrade(&inner);
            sel.connect_selected_notify(move |_| {
                if let Some(rc) = w.upgrade() {
                    on_selection_changed(&rc);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            details_btn.connect_clicked(move |_| {
                if let Some(rc) = w.upgrade() {
                    open_inspector_for_selected(&rc);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            end_btn.connect_clicked(move |_| {
                if let Some(rc) = w.upgrade() {
                    end_selected_task(&rc, false);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            let pop_w = more_pop.downgrade();
            kill_btn.connect_clicked(move |_| {
                if let Some(p) = pop_w.upgrade() {
                    p.popdown();
                }
                if let Some(rc) = w.upgrade() {
                    end_selected_task(&rc, true);
                }
            });
        }

        Self { root: outer, inner }
    }
}

fn active_sort(st: &ProcPageInner) -> (ColKey, bool) {
    let Some(sorter) = st.cv.sorter().and_downcast::<gtk4::ColumnViewSorter>() else {
        return (ColKey::Cpu, true);
    };
    let primary = sorter.primary_sort_column();
    let col = st
        .cols
        .iter()
        .find_map(|(&k, c)| {
            if primary.as_ref() == Some(c) {
                Some(k)
            } else {
                None
            }
        })
        .unwrap_or(ColKey::Cpu);
    let desc = sorter.primary_sort_order() == gtk4::SortType::Descending;
    (col, desc)
}

fn row_from_tree_row(tr: &gtk4::TreeListRow) -> Option<SharedRow> {
    let obj = tr.item()?;
    let boxed = obj.downcast_ref::<glib::BoxedAnyObject>()?;
    let row = boxed.borrow::<SharedRow>().clone();
    Some(row)
}

fn selected_row(st: &ProcPageInner) -> Option<SharedRow> {
    let tr = st.sel.selected_item().and_downcast::<gtk4::TreeListRow>()?;
    row_from_tree_row(&tr)
}

fn proc_row_from_cache(p: &ProcEntry, cache: &mut HashMap<(u32, u64), SharedRow>) -> SharedRow {
    let key = (p.pid, p.start);
    let row = cache
        .entry(key)
        .or_insert_with(|| {
            let mut r = ProcRowData::new(
                RowKey::Proc(p.pid, p.start),
                format!("proc:{}:{}", p.pid, p.start),
                RowKind::Proc,
            );
            r.pid = Some(p.pid);
            r.ppid = p.ppid;
            r.start = Some(p.start);
            r.uid = p.uid;
            r.name = if p.kthread {
                format!("[{}]", p.name)
            } else {
                p.name.clone()
            };
            r.cmd = p.cmdline.clone();
            r.unit = p.unit.clone();
            Rc::new(RefCell::new(r))
        })
        .clone();

    let mut r = row.borrow_mut();
    r.cpu = Some(p.cpu_pct);
    r.mem = p.private_bytes;
    r.swap = p.swap_bytes;
    r.disk_bps = match (p.io_read_bps, p.io_write_bps) {
        (Some(rd), Some(wr)) => Some(rd + wr),
        (Some(rd), None) => Some(rd),
        (None, Some(wr)) => Some(wr),
        (None, None) => None,
    };
    r.disk_bytes_fallback = p
        .io_read_bytes
        .unwrap_or(0)
        .saturating_add(p.io_write_bytes.unwrap_or(0));
    r.gpu = p.gpu_util_pct;
    r.vram = p.gpu_mem_bytes.unwrap_or(0);
    r.targets.clear();
    r.targets.push((p.pid, p.start, p.uid));
    drop(r);
    row
}

type PendingSplice = (gio::ListStore, Vec<glib::BoxedAnyObject>);

fn fill_group(
    group_rc: &SharedRow,
    members: &[&ProcEntry],
    cache: &mut HashMap<(u32, u64), SharedRow>,
    live_kids: &mut HashSet<(u32, u64)>,
    sort_col: ColKey,
    desc: bool,
) -> Option<PendingSplice> {
    let mut kids: Vec<SharedRow> = members
        .iter()
        .map(|p| proc_row_from_cache(p, cache))
        .collect();
    for k in &kids {
        let kr = k.borrow();
        if let (Some(pid), Some(start)) = (kr.pid, kr.start) {
            live_kids.insert((pid, start));
        }
    }
    kids.sort_by(|a, b| cmp_row(a, b, sort_col, desc));

    let count = kids.len();
    let cpu_sum: f64 = kids.iter().filter_map(|k| k.borrow().cpu).sum();
    let mem_sum: u64 = kids.iter().map(|k| k.borrow().mem).sum();
    let swaps: Vec<u64> = kids.iter().filter_map(|k| k.borrow().swap).collect();
    let swap_sum = (!swaps.is_empty()).then(|| swaps.into_iter().sum());
    let disks: Vec<f64> = kids.iter().filter_map(|k| k.borrow().disk_bps).collect();
    let disk_sum = (!disks.is_empty()).then(|| disks.into_iter().sum());
    let disk_fb: u64 = kids
        .iter()
        .map(|k| k.borrow().disk_bytes_fallback)
        .fold(0u64, |acc, v| acc.saturating_add(v));
    let gpus: Vec<f64> = kids.iter().filter_map(|k| k.borrow().gpu).collect();
    let gpu_sum = (!gpus.is_empty()).then(|| gpus.into_iter().sum::<f64>().min(100.0));
    let vram_sum: u64 = kids.iter().map(|k| k.borrow().vram).sum();

    let first_uid = kids.first().and_then(|k| k.borrow().uid);
    let same_uid = first_uid.is_some() && kids.iter().all(|k| k.borrow().uid == first_uid);
    let targets: Vec<(u32, u64, Option<u32>)> = kids
        .iter()
        .filter_map(|k| k.borrow().targets.first().copied())
        .collect();
    let new_ids: Vec<(u32, u64)> = kids
        .iter()
        .filter_map(|k| {
            let kr = k.borrow();
            Some((kr.pid?, kr.start?))
        })
        .collect();

    let mut gr = group_rc.borrow_mut();
    gr.count = count;
    gr.cpu = Some(cpu_sum);
    gr.mem = mem_sum;
    gr.swap = swap_sum;
    gr.disk_bps = disk_sum;
    gr.disk_bytes_fallback = disk_fb;
    gr.gpu = gpu_sum;
    gr.vram = vram_sum;
    gr.uid = if same_uid { first_uid } else { None };
    gr.mixed_uids = !same_uid;
    gr.targets = targets;

    let pending_splice = if gr.child_ids != new_ids {
        gr.child_ids = new_ids;
        gr.children.as_ref().map(|store| {
            let objs: Vec<glib::BoxedAnyObject> =
                kids.into_iter().map(glib::BoxedAnyObject::new).collect();
            (store.clone(), objs)
        })
    } else {
        None
    };
    drop(gr);
    pending_splice
}

fn is_idle_proc_cell(txt: &str) -> bool {
    matches!(txt, "0.0%" | "0.0 %" | "0 B/s" | "0 B" | "–")
}

fn update_bound_cells_for(row_rc: &SharedRow) {
    let (updates, icon_update) = {
        let r = row_rc.borrow();
        let mut ups = Vec::with_capacity(r.cells.len());
        for (ckey, id, _, _, _) in ColKey::ALL {
            if let Some(weak_lbl) = r.cells.get(id) {
                if let Some(lbl) = weak_lbl.upgrade() {
                    ups.push((ckey, lbl, r.text(ckey)));
                }
            }
        }
        let ico_up = r
            .icon_img
            .as_ref()
            .and_then(|w| w.upgrade())
            .map(|im| (im, r.icon.clone(), r.kind == RowKind::App));
        (ups, ico_up)
    };
    for (ckey, lbl, txt) in updates {
        if lbl.text() != txt {
            lbl.set_label(&txt);
        }
        if ckey != ColKey::Name {
            if is_idle_proc_cell(&txt) {
                lbl.add_css_class("cell-idle");
            } else {
                lbl.remove_css_class("cell-idle");
            }
        }
    }
    if let Some((im, ico, is_app)) = icon_update {
        if let Some(ref gicon) = ico {
            let already_same = im
                .gicon()
                .as_ref()
                .is_some_and(|cur| cur.equal(Some(gicon)));
            if !already_same {
                im.set_from_gicon(gicon);
            }
            im.set_visible(true);
        } else {
            im.set_visible(is_app);
        }
    }
}

fn rebuild(rc: &Rc<RefCell<ProcPageInner>>, force: bool) {
    let (procs, query, include_kthreads, sort_col, desc, own_pid, ctx, sec_apps_rc, sec_procs_rc) = {
        let st = rc.borrow();
        let (sc, d) = active_sort(&st);
        (
            st.last_procs.clone(),
            st.search_text.trim().to_ascii_lowercase(),
            st.include_kthreads,
            sc,
            d,
            st.own_pid,
            st.ctx.clone(),
            Rc::clone(&st.sec_apps),
            Rc::clone(&st.sec_procs),
        )
    };

    let shown_procs: Vec<&ProcEntry> = procs
        .iter()
        .filter(|p| include_kthreads || !p.kthread)
        .filter(|p| {
            query.is_empty()
                || p.name.to_ascii_lowercase().contains(&query)
                || p.cmdline.to_ascii_lowercase().contains(&query)
                || p.pid.to_string() == query
                || p.pid.to_string().contains(&query)
        })
        .collect();

    let grouped: BTreeMap<String, Vec<&ProcEntry>> = group_apps(&procs, own_pid, Some(APP_ID));

    let mut st = rc.borrow_mut();

    // Snapshot expansion states before splicing
    let n_tree = st.tree.n_items();
    for i in 0..n_tree {
        if let Some(tr) = st.tree.row(i) {
            if let Some(row_rc) = row_from_tree_row(&tr) {
                let r = row_rc.borrow();
                if r.kind != RowKind::Proc {
                    st.expanded.insert(r.expand_key.clone(), tr.is_expanded());
                }
            }
        }
    }

    let sel_key_before = selected_row(&st).map(|r| r.borrow().key.clone());

    let mut assigned_pids: HashSet<u32> = HashSet::new();
    let mut live_app_ids: HashSet<String> = HashSet::new();
    let mut live_app_kids: HashSet<(u32, u64)> = HashSet::new();
    let mut app_rows: Vec<SharedRow> = Vec::new();

    // Split mutable caches cleanly out of st via std::mem::take so borrow checker stays happy
    let mut pending_splices: Vec<PendingSplice> = Vec::new();
    let mut app_rows_map = std::mem::take(&mut st.app_rows);
    let mut app_proc_map = std::mem::take(&mut st.app_proc_rows);
    let mut flat_map = std::mem::take(&mut st.flat_rows);

    struct MergedAppBucket<'a> {
        primary_id: String,
        resolved: crate::app_info::ResolvedApp,
        members: Vec<&'a ProcEntry>,
        seen_pids: HashSet<u32>,
    }
    let mut merged_buckets: BTreeMap<String, MergedAppBucket<'_>> = BTreeMap::new();

    for (app_id, members) in &grouped {
        let launched = members.iter().any(|m| {
            m.unit.as_deref().is_some_and(|u| {
                u.starts_with("app-") && (u.ends_with(".scope") || u.ends_with(".service"))
            })
        });
        let first_name = members.first().map(|m| m.name.as_str());
        let first_cmd = members.first().map(|m| m.cmdline.as_str());
        let Some(resolved) = ctx
            .app_resolver
            .resolve_app(app_id, first_name, first_cmd, launched)
        else {
            continue;
        };
        let bucket_key = canonical_app_bucket_key(&resolved);
        let entry = merged_buckets
            .entry(bucket_key)
            .or_insert_with(|| MergedAppBucket {
                primary_id: app_id.clone(),
                resolved: resolved.clone(),
                members: Vec::new(),
                seen_pids: HashSet::new(),
            });
        for m in members {
            if entry.seen_pids.insert(m.pid) {
                entry.members.push(*m);
            }
        }
    }

    for (bucket_key, bucket) in merged_buckets {
        let resolved = bucket.resolved;
        let members = bucket.members;
        let name_lower = resolved.display_name.to_ascii_lowercase();
        let app_lower = bucket.primary_id.to_ascii_lowercase();
        let matches = query.is_empty()
            || name_lower.contains(&query)
            || app_lower.contains(&query)
            || members.iter().any(|m| {
                m.name.to_ascii_lowercase().contains(&query) || m.pid.to_string().contains(&query)
            });
        for m in &members {
            assigned_pids.insert(m.pid);
        }
        if !matches {
            continue;
        }

        let row_rc = app_rows_map
            .entry(bucket_key.clone())
            .or_insert_with(|| {
                let mut r = ProcRowData::new(
                    RowKey::App(bucket_key.clone()),
                    format!("app:{bucket_key}"),
                    RowKind::App,
                );
                r.cmd = bucket.primary_id.clone();
                Rc::new(RefCell::new(r))
            })
            .clone();
        {
            let mut r = row_rc.borrow_mut();
            r.name = resolved.display_name;
            r.icon = resolved.icon;
        }
        live_app_ids.insert(bucket_key);
        if let Some(sp) = fill_group(
            &row_rc,
            &members,
            &mut app_proc_map,
            &mut live_app_kids,
            sort_col,
            desc,
        ) {
            pending_splices.push(sp);
        }
        app_rows.push(row_rc);
    }

    app_rows.sort_by(|a, b| cmp_row(a, b, sort_col, desc));

    let others: Vec<&ProcEntry> = procs
        .iter()
        .filter(|p| !assigned_pids.contains(&p.pid) && !p.kthread)
        .filter(|p| {
            query.is_empty()
                || p.name.to_ascii_lowercase().contains(&query)
                || p.cmdline.to_ascii_lowercase().contains(&query)
                || p.pid.to_string().contains(&query)
        })
        .collect();
    let has_others = !others.is_empty();
    if has_others {
        let sys_rc = app_rows_map
            .entry(SYSTEM_KEY.to_string())
            .or_insert_with(|| {
                let mut r = ProcRowData::new(
                    RowKey::App(SYSTEM_KEY.to_string()),
                    format!("app:{SYSTEM_KEY}"),
                    RowKind::App,
                );
                r.name = "System processes".into();
                r.cmd = "Services and background processes".into();
                Rc::new(RefCell::new(r))
            })
            .clone();
        live_app_ids.insert(SYSTEM_KEY.to_string());
        if let Some(sp) = fill_group(
            &sys_rc,
            &others,
            &mut app_proc_map,
            &mut live_app_kids,
            sort_col,
            desc,
        ) {
            pending_splices.push(sp);
        }
        app_rows.push(sys_rc);
    }

    let mut flat_rows: Vec<SharedRow> = shown_procs
        .iter()
        .map(|p| proc_row_from_cache(p, &mut flat_map))
        .collect();
    let live_flat: HashSet<(u32, u64)> = shown_procs.iter().map(|p| (p.pid, p.start)).collect();
    flat_rows.sort_by(|a, b| cmp_row(a, b, sort_col, desc));

    app_rows_map.retain(|k, _| live_app_ids.contains(k));
    app_proc_map.retain(|k, _| live_app_kids.contains(k));
    flat_map.retain(|k, _| live_flat.contains(k));
    st.expanded.retain(|k, _| {
        k == SECTION_APPS
            || k == SECTION_PROCS
            || k.strip_prefix("app:")
                .is_some_and(|id| live_app_ids.contains(id))
    });

    st.app_rows = app_rows_map;
    st.app_proc_rows = app_proc_map;
    st.flat_rows = flat_map;

    let n_apps = app_rows.len().saturating_sub(usize::from(has_others));
    sec_apps_rc.borrow_mut().name = format!("Apps ({n_apps})");
    sec_procs_rc.borrow_mut().name = format!("Processes ({})", shown_procs.len());

    let cpu_total: f64 = shown_procs.iter().map(|p| p.cpu_pct).sum();
    let sum_text = if procs.is_empty() {
        "Reading processes…".to_string()
    } else {
        format!(
            "{n_apps} app{} · {} of {} process{} · CPU {cpu_total:.1}%",
            if n_apps == 1 { "" } else { "s" },
            shown_procs.len(),
            procs.len(),
            if procs.len() == 1 { "" } else { "es" },
        )
    };
    st.summary.set_text(&sum_text);

    // Queue root and section splices to execute after releasing all RefCell borrows
    let new_app_keys: Vec<RowKey> = app_rows.iter().map(|r| r.borrow().key.clone()).collect();
    let new_flat_keys: Vec<RowKey> = flat_rows.iter().map(|r| r.borrow().key.clone()).collect();

    if !st.order_set {
        let items = vec![
            glib::BoxedAnyObject::new(Rc::clone(&sec_apps_rc)),
            glib::BoxedAnyObject::new(Rc::clone(&sec_procs_rc)),
        ];
        pending_splices.push((st.root_store.clone(), items));
        st.order_set = true;
    }

    if force || new_app_keys != st.sec_app_keys {
        st.sec_app_keys = new_app_keys;
        let child_store = sec_apps_rc.borrow().children.clone();
        if let Some(store) = child_store {
            let objs: Vec<glib::BoxedAnyObject> = app_rows
                .iter()
                .cloned()
                .map(glib::BoxedAnyObject::new)
                .collect();
            pending_splices.push((store, objs));
        }
    }
    if force || new_flat_keys != st.sec_flat_keys {
        st.sec_flat_keys = new_flat_keys;
        let child_store = sec_procs_rc.borrow().children.clone();
        if let Some(store) = child_store {
            let objs: Vec<glib::BoxedAnyObject> = flat_rows
                .iter()
                .cloned()
                .map(glib::BoxedAnyObject::new)
                .collect();
            pending_splices.push((store, objs));
        }
    }

    // Collect rows to refresh bound cell labels outside borrow
    let mut to_refresh: Vec<SharedRow> = vec![sec_apps_rc, sec_procs_rc];
    to_refresh.extend(st.app_rows.values().cloned());
    to_refresh.extend(st.app_proc_rows.values().cloned());
    to_refresh.extend(st.flat_rows.values().cloned());

    // Update column titles with live totals
    let tots = totals_for(&shown_procs);
    for (ckey, _id, title, _chars, _tip) in ColKey::ALL {
        let want = match tots.get(&ckey) {
            Some(sum) if !sum.is_empty() => format!("{title}\n{sum}"),
            _ => title.to_string(),
        };
        if let Some(col) = st.cols.get(&ckey) {
            if col.title().as_deref() != Some(want.as_str()) {
                col.set_title(Some(&want));
            }
        }
    }
    let need_align = !st.aligned && st.align_id.is_none() && st.shown;
    if need_align {
        let w = Rc::downgrade(rc);
        let id = glib::idle_add_local_once(move || {
            if let Some(inner) = w.upgrade() {
                inner.borrow_mut().align_id = None;
                align_headers(&inner);
            }
        });
        st.align_id = Some(id);
    }
    let rebuilding = Rc::clone(&st.rebuilding);
    let sel = st.sel.clone();
    let tree = st.tree.clone();
    let expanded_snap = st.expanded.clone();
    drop(st);

    // Mutate GTK ListStores and selection outside any RefCell borrow so synchronous
    // SingleSelection notify signals never collide with rebuild().
    rebuilding.set(true);
    let freeze = sel.freeze_notify();
    for (store, objs) in pending_splices {
        store.splice(0, store.n_items(), &objs);
    }

    // Restore expansion state iteratively
    let mut i = 0u32;
    while i < tree.n_items() {
        if let Some(tr) = tree.row(i) {
            let want = row_from_tree_row(&tr).and_then(|row_rc| {
                let r = row_rc.borrow();
                if r.kind != RowKind::Proc {
                    expanded_snap.get(&r.expand_key).copied()
                } else {
                    None
                }
            });
            if let Some(w) = want {
                if tr.is_expanded() != w {
                    tr.set_expanded(w);
                }
            }
        }
        i += 1;
    }

    // Restore selection by RowKey
    if let Some(ref sk) = sel_key_before {
        let mut hit = None;
        for idx in 0..tree.n_items() {
            if let Some(tr) = tree.row(idx) {
                let matched =
                    row_from_tree_row(&tr).is_some_and(|row_rc| &row_rc.borrow().key == sk);
                if matched {
                    hit = Some(idx);
                    break;
                }
            }
        }
        sel.set_selected(hit.unwrap_or(gtk4::INVALID_LIST_POSITION));
    }
    drop(freeze);
    rebuilding.set(false);
    sync_selection_bar(rc);

    for row_rc in to_refresh {
        update_bound_cells_for(&row_rc);
    }
}

fn align_headers(rc: &Rc<RefCell<ProcPageInner>>) {
    let (shown, cv) = {
        let st = rc.borrow();
        (st.shown, st.cv.clone())
    };
    if !shown {
        return;
    }
    let mut found = 0usize;
    let mut stack: Vec<gtk4::Widget> = vec![cv.upcast()];
    while let Some(w) = stack.pop() {
        if let Some(lbl) = w.downcast_ref::<gtk4::Label>() {
            if has_column_title_ancestor(&w) {
                found += 1;
                let text = lbl.text();
                let title = text.split('\n').next().unwrap_or("");
                for (_, _, col_title, _, tip) in ColKey::ALL {
                    if col_title == title {
                        if let Some(t) = tip {
                            lbl.set_tooltip_text(Some(t));
                        }
                        break;
                    }
                }
                if title != "Name" {
                    lbl.set_xalign(1.0);
                    lbl.set_justify(gtk4::Justification::Right);
                    lbl.set_hexpand(true);
                }
            }
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            stack.push(c);
        }
    }
    if found > 0 {
        rc.borrow_mut().aligned = true;
    }
}

fn refusal_for_row(r: &ProcRowData, own_pid: u32) -> Option<String> {
    for &(pid, _, _) in &r.targets {
        if let Err(why) = validate_signal_target(pid, own_pid) {
            return Some(why);
        }
    }
    if let Some(pid) = r.pid {
        if let Err(why) = validate_signal_target(pid, own_pid) {
            return Some(why);
        }
    }
    None
}

fn on_selection_changed(rc: &Rc<RefCell<ProcPageInner>>) {
    let (rebuilding, close_dlg) = {
        let st = rc.borrow();
        (
            st.rebuilding.get(),
            st.inspector.as_ref().map(|i| i.dialog.clone()),
        )
    };

    if !rebuilding {
        if let Some(dlg) = close_dlg {
            close_inspector(rc);
            dlg.close();
        }
    }
    sync_selection_bar(rc);
}

fn sync_selection_bar(rc: &Rc<RefCell<ProcPageInner>>) {
    let (
        sel_row,
        own_pid,
        own_uid,
        action_bar,
        sel_lbl,
        details_btn,
        end_btn,
        kill_btn,
        more_act_btn,
    ) = {
        let st = rc.borrow();
        (
            selected_row(&st),
            st.own_pid,
            st.own_uid,
            st.action_bar.clone(),
            st.sel_lbl.clone(),
            st.details_btn.clone(),
            st.end_btn.clone(),
            st.kill_btn.clone(),
            st.more_act_btn.clone(),
        )
    };

    let (show_bar, is_proc, mine, sel_text, refusal_tip) = if let Some(ref row_rc) = sel_row {
        let r = row_rc.borrow();
        if r.kind == RowKind::Section {
            (
                false,
                false,
                false,
                String::new(),
                Some("Select an app or a process to stop it".to_string()),
            )
        } else {
            let is_p = r.kind == RowKind::Proc && r.pid.is_some();
            let ref_msg = refusal_for_row(&r, own_pid);
            let own_ok = !r.mixed_uids && r.uid == Some(own_uid);
            let can_sig = own_ok && ref_msg.is_none();
            let tip =
                if !can_sig {
                    Some(ref_msg.unwrap_or_else(|| {
                        "Owned by another user: stopping it needs root".to_string()
                    }))
                } else {
                    None
                };
            let title = if let Some(pid) = r.pid {
                format!("{} (PID {pid})", r.name)
            } else if r.count > 0 {
                format!("{} ({} processes)", r.name, r.count)
            } else {
                r.name.clone()
            };
            let label = match tip.as_deref() {
                Some(why) => format!("{title} · {why}"),
                None => title,
            };
            (true, is_p, can_sig, label, tip)
        }
    } else {
        (
            false,
            false,
            false,
            String::new(),
            Some("Select an app or a process to stop it".to_string()),
        )
    };

    action_bar.set_visible(show_bar);
    sel_lbl.set_text(&sel_text);
    details_btn.set_visible(is_proc);
    details_btn.set_sensitive(is_proc);
    end_btn.set_sensitive(mine);
    kill_btn.set_sensitive(mine);
    more_act_btn.set_sensitive(mine);
    end_btn.set_tooltip_text(Some(
        refusal_tip
            .as_deref()
            .unwrap_or("Ask the selected app or process to quit (SIGTERM)"),
    ));
    kill_btn.set_tooltip_text(Some(
        refusal_tip
            .as_deref()
            .unwrap_or("Kill the selected app or process (SIGKILL)"),
    ));
}

fn collapse_all(rc: &Rc<RefCell<ProcPageInner>>) {
    let mut st = rc.borrow_mut();
    st.expanded.insert(SECTION_APPS.to_string(), false);
    st.expanded.insert(SECTION_PROCS.to_string(), false);
    let app_keys: Vec<String> = st
        .app_rows
        .values()
        .map(|r| r.borrow().expand_key.clone())
        .collect();
    for ek in app_keys {
        st.expanded.insert(ek, false);
    }
    let tree = st.tree.clone();
    drop(st);

    let mut i = 0u32;
    while i < tree.n_items() {
        if let Some(tr) = tree.row(i) {
            let should_collapse = row_from_tree_row(&tr)
                .is_some_and(|row_rc| row_rc.borrow().kind != RowKind::Proc)
                && tr.is_expanded();
            if should_collapse {
                tr.set_expanded(false);
            }
        }
        i += 1;
    }
}

fn end_selected_task(rc: &Rc<RefCell<ProcPageInner>>, force_kill: bool) {
    let (sel_row, own_pid, own_uid, ctx) = {
        let st = rc.borrow();
        (selected_row(&st), st.own_pid, st.own_uid, st.ctx.clone())
    };
    let Some(row_rc) = sel_row else {
        return;
    };
    let (what, targets) = {
        let r = row_rc.borrow();
        if r.kind == RowKind::Section || refusal_for_row(&r, own_pid).is_some() {
            return;
        }
        let targets: Vec<(u32, u64)> = r
            .targets
            .iter()
            .filter(|&&(pid, _, uid)| {
                uid == Some(own_uid) && validate_signal_target(pid, own_pid).is_ok()
            })
            .map(|&(pid, start, _)| (pid, start))
            .collect();
        if targets.is_empty() {
            return;
        }
        let what = if r.kind == RowKind::App {
            r.name.clone()
        } else {
            format!("{} (PID {})", r.name, r.pid.unwrap_or(0))
        };
        (what, targets)
    };
    ask_signal(rc, &ctx, what, targets, force_kill);
}

fn ask_signal(
    rc: &Rc<RefCell<ProcPageInner>>,
    ctx: &PageContext,
    what: String,
    targets: Vec<(u32, u64)>,
    force_kill: bool,
) {
    let n = targets.len();
    let who = if n > 1 {
        format!("its {n} processes")
    } else {
        "it".to_string()
    };
    let (heading, body, confirm_lbl) = if force_kill {
        (
            format!("Force stop {what}?"),
            format!("Kills {who} at once (SIGKILL). It gets no chance to save anything."),
            "Force Stop",
        )
    } else {
        (
            format!("Stop {what}?"),
            format!("Asks {who} to quit (SIGTERM). Unsaved work may be lost."),
            "Stop",
        )
    };
    let w = Rc::downgrade(rc);
    confirm_dialog(&ctx.window, &heading, &body, confirm_lbl, true, move || {
        if let Some(inner) = w.upgrade() {
            dispatch_signal(&inner, &what, &targets, force_kill);
        }
    });
}

fn dispatch_signal(
    rc: &Rc<RefCell<ProcPageInner>>,
    what: &str,
    targets: &[(u32, u64)],
    force_kill: bool,
) {
    let (ctx, fake_mode) = {
        let mut st = rc.borrow_mut();
        if let Some(old_id) = st.quit_timer.take() {
            old_id.remove();
        }
        (st.ctx.clone(), st.fake_mode)
    };
    for &(pid, starttime) in targets {
        ctx.hub.send(GuiCommand::SignalProcess {
            pid,
            starttime,
            force_kill,
        });
    }
    if force_kill || fake_mode || targets.is_empty() {
        return;
    }

    let targets_check = targets.to_vec();
    let what_owned = what.to_string();
    let w = Rc::downgrade(rc);
    let src_id = glib::timeout_add_local_once(Duration::from_millis(3000), move || {
        let Some(inner) = w.upgrade() else {
            return;
        };
        inner.borrow_mut().quit_timer = None;
        let left: Vec<(u32, u64)> = targets_check
            .into_iter()
            .filter(|&(pid, start)| inspect_process(Path::new("/"), pid, Some(start)).alive)
            .collect();
        if !left.is_empty() {
            let (ctx_c, shown) = {
                let st = inner.borrow();
                (st.ctx.clone(), st.shown)
            };
            if !shown {
                return;
            }
            let w2 = Rc::downgrade(&inner);
            let what2 = what_owned.clone();
            confirm_dialog(
                &ctx_c.window,
                &format!("{what_owned} is still running"),
                "It did not quit within 3 seconds. Force it to stop (SIGKILL)? It gets no chance to save anything.",
                "Force quit",
                true,
                move || {
                    if let Some(inner2) = w2.upgrade() {
                        dispatch_signal(&inner2, &what2, &left, true);
                    }
                },
            );
        }
    });
    rc.borrow_mut().quit_timer = Some(src_id);
}

fn open_inspector_for_selected(rc: &Rc<RefCell<ProcPageInner>>) {
    let sel = {
        let st = rc.borrow();
        selected_row(&st)
    };
    let Some(row_rc) = sel else {
        return;
    };
    let (kind, pid, start, ppid, uid, unit, name) = {
        let r = row_rc.borrow();
        (
            r.kind,
            r.pid,
            r.start,
            r.ppid,
            r.uid,
            r.unit.clone(),
            r.name.clone(),
        )
    };
    if kind != RowKind::Proc {
        return;
    }
    let (Some(pid), Some(start)) = (pid, start) else {
        return;
    };

    if let Some(old_dlg) = rc.borrow().inspector.as_ref().map(|i| i.dialog.clone()) {
        close_inspector(rc);
        old_dlg.close();
    }

    let ctx = rc.borrow().ctx.clone();
    let dialog = adw::Dialog::builder()
        .title(if name.is_empty() {
            "Process details"
        } else {
            &name
        })
        .content_width(460)
        .content_height(640)
        .build();

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());

    let stack = gtk4::Stack::new();
    stack.set_vexpand(true);
    stack.set_transition_type(gtk4::StackTransitionType::Crossfade);
    tv.set_content(Some(&stack));

    let main_page = adw::PreferencesPage::new();
    let status_page = adw::StatusPage::new();
    stack.add_named(&main_page, Some("main"));
    stack.add_named(&status_page, Some("status"));

    let mut vals: HashMap<&'static str, gtk4::Label> = HashMap::new();

    let info_grp = adw::PreferencesGroup::new();
    info_grp.set_title("Process");
    for (key, cap) in INFO_ROWS {
        let (row, val) = make_value_row(cap, key);
        info_grp.add(&row);
        vals.insert(key, val);
    }
    main_page.add(&info_grp);

    let mem_grp = adw::PreferencesGroup::new();
    mem_grp.set_title("Memory");
    for (key, cap) in MEMORY_ROWS {
        let (row, val) = make_value_row(cap, key);
        mem_grp.add(&row);
        vals.insert(key, val);
    }
    main_page.add(&mem_grp);

    let cmd_grp = adw::PreferencesGroup::new();
    cmd_grp.set_title("Command");
    let cmd_row = adw::ActionRow::new();
    cmd_row.set_title("Executable");
    cmd_row.set_subtitle("–");
    let copy_btn = gtk4::Button::with_label("Copy command");
    copy_btn.set_sensitive(false);
    copy_btn.set_valign(gtk4::Align::Center);
    copy_btn.set_tooltip_text(Some("Put the full command line on the clipboard"));
    cmd_row.add_suffix(&copy_btn);
    cmd_grp.add(&cmd_row);
    let (args_row, args_val) = make_value_row("Arguments", "args");
    cmd_grp.add(&args_row);
    vals.insert("args", args_val);
    main_page.add(&cmd_grp);

    let prio_grp = adw::PreferencesGroup::new();
    prio_grp.set_title("Priority");
    prio_grp.set_description(Some(
        "Nice value: lower runs sooner. Raising the priority (a lower value) may need privileges.",
    ));
    let spin = adw::SpinRow::with_range(-20.0, 19.0, 1.0);
    spin.set_title("Nice");
    spin.set_sensitive(false);
    let apply_btn = gtk4::Button::with_label("Apply");
    apply_btn.add_css_class("suggested-action");
    apply_btn.set_sensitive(false);
    apply_btn.set_valign(gtk4::Align::Center);
    spin.add_suffix(&apply_btn);
    prio_grp.add(&spin);
    main_page.add(&prio_grp);

    let bottom = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    bottom.set_halign(gtk4::Align::End);
    bottom.set_margin_top(6);
    bottom.set_margin_bottom(6);
    bottom.set_margin_start(10);
    bottom.set_margin_end(10);
    bottom.add_css_class("toolbar");

    let stop_btn = gtk4::Button::with_label("Stop");
    stop_btn.set_tooltip_text(Some("Ask this process to quit (SIGTERM)"));
    stop_btn.set_sensitive(false);
    let force_btn = gtk4::Button::with_label("Force Stop");
    force_btn.add_css_class("destructive-action");
    force_btn.set_tooltip_text(Some("Kill this process (SIGKILL)"));
    force_btn.set_sensitive(false);
    bottom.append(&stop_btn);
    bottom.append(&force_btn);
    tv.add_bottom_bar(&bottom);

    dialog.set_child(Some(&tv));

    // Wire inspector signals using weak refs
    {
        let w = Rc::downgrade(rc);
        copy_btn.connect_clicked(move |_| {
            let Some(inner) = w.upgrade() else {
                return;
            };
            let (line, toast) = {
                let st = inner.borrow();
                let Some(ref insp) = st.inspector else {
                    return;
                };
                if insp.gone || insp.cmdline_full.is_empty() {
                    return;
                }
                (insp.cmdline_full.clone(), st.ctx.toast.clone())
            };
            if let Some(disp) = gtk4::gdk::Display::default() {
                disp.clipboard().set_text(&line);
                toast("Command line copied");
            }
        });
    }
    {
        let w = Rc::downgrade(rc);
        apply_btn.connect_clicked(move |_| {
            let Some(inner) = w.upgrade() else {
                return;
            };
            let mut st = inner.borrow_mut();
            let own_pid = st.own_pid;
            let own_uid = st.own_uid;
            let fake_mode = st.fake_mode;
            let hub = Rc::clone(&st.ctx.hub);
            let toast = Rc::clone(&st.ctx.toast);
            let Some(ref mut insp) = st.inspector else {
                return;
            };
            if insp.gone
                || insp.row_uid != Some(own_uid)
                || validate_signal_target(insp.pid, own_pid).is_err()
            {
                return;
            }
            let nice = insp.spin.value().round() as i32;
            let pid_i = insp.pid;
            let start_i = insp.start;
            insp.pending_nice = Some(nice);
            drop(st);
            if fake_mode {
                toast("Demo mode: priority not changed");
            } else {
                hub.send(GuiCommand::SetProcessPriority {
                    pid: pid_i,
                    starttime: start_i,
                    nice,
                });
            }
        });
    }
    {
        let w = Rc::downgrade(rc);
        stop_btn.connect_clicked(move |_| {
            if let Some(inner) = w.upgrade() {
                inspector_stop(&inner, false);
            }
        });
    }
    {
        let w = Rc::downgrade(rc);
        force_btn.connect_clicked(move |_| {
            if let Some(inner) = w.upgrade() {
                inspector_stop(&inner, true);
            }
        });
    }
    {
        let w = Rc::downgrade(rc);
        dialog.connect_closed(move |_| {
            if let Some(inner) = w.upgrade() {
                close_inspector(&inner);
            }
        });
    }

    let insp = InspectorState {
        dialog: dialog.clone(),
        pid,
        start,
        ppid,
        unit,
        row_uid: uid,
        gone: false,
        stack,
        main_page,
        status_page,
        vals,
        cmd_row,
        copy_btn,
        spin,
        apply_btn,
        stop_btn,
        force_btn,
        last_nice: None,
        cmdline_full: String::new(),
        pending_nice: None,
    };

    rc.borrow_mut().inspector = Some(insp);
    dialog.present(Some(&ctx.window));
    arm_inspector_timer(rc);
}

fn inspector_stop(rc: &Rc<RefCell<ProcPageInner>>, force_kill: bool) {
    let (ctx, what, pid, start) = {
        let st = rc.borrow();
        let Some(ref insp) = st.inspector else {
            return;
        };
        if insp.gone || insp.row_uid != Some(st.own_uid) {
            return;
        }
        let name = insp
            .vals
            .get("name")
            .map(|l| l.text().to_string())
            .filter(|s| !s.is_empty() && s != "–")
            .unwrap_or_else(|| "the process".into());
        (
            st.ctx.clone(),
            format!("{name} (PID {})", insp.pid),
            insp.pid,
            insp.start,
        )
    };
    ask_signal(rc, &ctx, what, vec![(pid, start)], force_kill);
}

fn arm_inspector_timer(rc: &Rc<RefCell<ProcPageInner>>) {
    let (pid, start, shown, ctx) = {
        let mut st = rc.borrow_mut();
        if let Some(old) = st.insp_timer.take() {
            old.remove();
        }
        let Some(ref insp) = st.inspector else {
            return;
        };
        if insp.gone || !st.shown {
            return;
        }
        (insp.pid, insp.start, st.shown, st.ctx.clone())
    };
    if !shown {
        return;
    }
    ctx.hub.send(GuiCommand::InspectProcess {
        pid,
        expected_start: Some(start),
    });

    let w = Rc::downgrade(rc);
    let src_id = glib::timeout_add_local(Duration::from_millis(INSPECT_MS), move || {
        let Some(inner) = w.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let mut st = inner.borrow_mut();
        let active = st.shown && st.inspector.as_ref().is_some_and(|i| !i.gone);
        if !active {
            st.insp_timer = None;
            return glib::ControlFlow::Break;
        }
        if let Some(ref insp) = st.inspector {
            st.ctx.hub.send(GuiCommand::InspectProcess {
                pid: insp.pid,
                expected_start: Some(insp.start),
            });
        }
        glib::ControlFlow::Continue
    });
    rc.borrow_mut().insp_timer = Some(src_id);
}

fn stop_inspector_timer(rc: &Rc<RefCell<ProcPageInner>>) {
    let mut st = rc.borrow_mut();
    if let Some(id) = st.insp_timer.take() {
        id.remove();
    }
}

fn close_inspector(rc: &Rc<RefCell<ProcPageInner>>) {
    let mut st = rc.borrow_mut();
    if let Some(id) = st.insp_timer.take() {
        id.remove();
    }
    st.inspector = None;
}

impl PageWidget for ProcessesPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn can_park(&self) -> bool {
        self.inner.borrow().inspector.is_none()
    }

    fn wants_processes(&self) -> bool {
        true
    }

    fn on_shown(&mut self) {
        let hub = {
            let mut st = self.inner.borrow_mut();
            st.shown = true;
            Rc::clone(&st.ctx.hub)
        };
        hub.send(GuiCommand::RefreshProcesses);
        arm_inspector_timer(&self.inner);
        if !self.inner.borrow().last_procs.is_empty() {
            rebuild(&self.inner, true);
        }
    }

    fn on_hidden(&mut self) {
        let (rebuilding, sel, root_store, apps_store, procs_store) = {
            let mut st = self.inner.borrow_mut();
            st.shown = false;
            st.aligned = false;
            if let Some(id) = st.align_id.take() {
                id.remove();
            }
            if let Some(id) = st.quit_timer.take() {
                id.remove();
            }
            if let Some(id) = st.insp_timer.take() {
                id.remove();
            }
            st.order_set = false;
            st.pending_procs = None;
            st.sec_app_keys.clear();
            st.sec_app_keys.shrink_to_fit();
            st.sec_flat_keys.clear();
            st.sec_flat_keys.shrink_to_fit();
            st.app_rows.clear();
            st.app_rows.shrink_to_fit();
            st.app_proc_rows.clear();
            st.app_proc_rows.shrink_to_fit();
            st.flat_rows.clear();
            st.flat_rows.shrink_to_fit();
            st.last_procs.clear();
            st.last_procs.shrink_to_fit();
            let apps_store = st.sec_apps.borrow().children.clone();
            let procs_store = st.sec_procs.borrow().children.clone();
            (
                Rc::clone(&st.rebuilding),
                st.sel.clone(),
                st.root_store.clone(),
                apps_store,
                procs_store,
            )
        };
        rebuilding.set(true);
        let freeze = sel.freeze_notify();
        sel.set_selected(gtk4::INVALID_LIST_POSITION);
        root_store.remove_all();
        if let Some(s) = apps_store {
            s.remove_all();
        }
        if let Some(s) = procs_store {
            s.remove_all();
        }
        drop(freeze);
        rebuilding.set(false);
    }

    fn on_processes(&mut self, procs: &[ProcEntry], _apps: &[AppMemoryRow]) {
        {
            let st = &mut *self.inner.borrow_mut();
            let shown = st.shown;
            if !buffer_or_apply_procs(st.paused, &mut st.pending_procs, &mut st.last_procs, procs)
                || !shown
            {
                return;
            }
        }
        rebuild(&self.inner, false);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::ProcessDetailsLoaded(det) => {
                let mut st = self.inner.borrow_mut();
                let own_pid = st.own_pid;
                let own_uid = st.own_uid;
                let shown = st.shown;
                if !shown {
                    return;
                }
                let mut stop_timer = false;
                if let Some(ref mut insp) = st.inspector {
                    if det.pid == insp.pid {
                        insp.apply_details(det, own_pid, own_uid);
                        if insp.gone {
                            stop_timer = true;
                        }
                    }
                }
                if stop_timer {
                    if let Some(id) = st.insp_timer.take() {
                        id.remove();
                    }
                }
            }
            GuiEvent::ActionOk(_) => {
                let (pid, start, hub, should_refresh) = {
                    let mut st = self.inner.borrow_mut();
                    let Some(ref mut insp) = st.inspector else {
                        return;
                    };
                    if let Some(eff) = insp.pending_nice.take() {
                        insp.set_val("nice", &eff.to_string());
                        insp.last_nice = Some(eff);
                        (insp.pid, insp.start, Rc::clone(&st.ctx.hub), true)
                    } else {
                        (0, 0, Rc::clone(&st.ctx.hub), false)
                    }
                };
                if should_refresh {
                    hub.send(GuiCommand::InspectProcess {
                        pid,
                        expected_start: Some(start),
                    });
                }
            }
            GuiEvent::ActionErr(_) => {
                let mut st = self.inner.borrow_mut();
                if let Some(ref mut insp) = st.inspector {
                    insp.pending_nice = None;
                }
                drop(st);
                stop_inspector_timer(&self.inner);
                arm_inspector_timer(&self.inner);
            }
            _ => {}
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        let narrow = level >= 3;
        let (cols, cv, shown, align_id, toolbar, action_bar, search_entry) = {
            let st = self.inner.borrow();
            (
                st.cols.clone(),
                st.cv.clone(),
                st.shown,
                st.align_id.is_some(),
                st.toolbar.clone(),
                st.action_bar.clone(),
                st.search_entry.clone(),
            )
        };
        toolbar.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        action_bar.set_orientation(if narrow {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        search_entry.set_placeholder_text(Some(if narrow {
            "Filter processes"
        } else {
            "Filter by name, command or PID"
        }));

        let mut changed = false;
        for (ckey, col) in cols {
            let hide = (level >= 1 && matches!(ckey, ColKey::Disk | ColKey::Vram | ColKey::Swap))
                || (narrow && matches!(ckey, ColKey::Pid | ColKey::Gpu));
            let want = !hide;
            if col.is_visible() != want {
                col.set_visible(want);
                changed = true;
            }
        }
        if changed {
            let mut st = self.inner.borrow_mut();
            st.aligned = false;
            if shown && !align_id {
                let w = Rc::downgrade(&self.inner);
                st.align_id = Some(glib::idle_add_local_once(move || {
                    if let Some(inner) = w.upgrade() {
                        inner.borrow_mut().align_id = None;
                        align_headers(&inner);
                    }
                }));
            }
        }
        let _ = cv;
    }
}

impl Drop for ProcessesPage {
    fn drop(&mut self) {
        Self::cleanup_inner(&self.inner);
    }
}

impl ProcessesPage {
    fn cleanup_inner(inner: &Rc<RefCell<ProcPageInner>>) {
        let (rebuilding, sel, cv, root_store, apps_store, procs_store) = {
            let mut st = inner.borrow_mut();
            st.shown = false;
            if let Some(id) = st.align_id.take() {
                id.remove();
            }
            if let Some(id) = st.quit_timer.take() {
                id.remove();
            }
            if let Some(id) = st.insp_timer.take() {
                id.remove();
            }
            st.pending_procs = None;
            st.sec_app_keys.clear();
            st.sec_app_keys.shrink_to_fit();
            st.sec_flat_keys.clear();
            st.sec_flat_keys.shrink_to_fit();
            st.app_rows.clear();
            st.app_rows.shrink_to_fit();
            st.app_proc_rows.clear();
            st.app_proc_rows.shrink_to_fit();
            st.flat_rows.clear();
            st.flat_rows.shrink_to_fit();
            st.last_procs.clear();
            st.last_procs.shrink_to_fit();
            let apps_store = st.sec_apps.borrow().children.clone();
            let procs_store = st.sec_procs.borrow().children.clone();
            (
                Rc::clone(&st.rebuilding),
                st.sel.clone(),
                st.cv.clone(),
                st.root_store.clone(),
                apps_store,
                procs_store,
            )
        };
        rebuilding.set(true);
        let freeze = sel.freeze_notify();
        cv.set_model(None::<&gtk4::SelectionModel>);
        root_store.remove_all();
        if let Some(s) = apps_store {
            s.remove_all();
        }
        if let Some(s) = procs_store {
            s.remove_all();
        }
        drop(freeze);
        rebuilding.set(false);
    }
}

pub fn canonical_app_bucket_key(resolved: &crate::app_info::ResolvedApp) -> String {
    if let Some(ref did) = resolved.desktop_id {
        let trimmed = did.trim();
        if !trimmed.is_empty() {
            return format!("desktop:{}", trimmed.to_ascii_lowercase());
        }
    }
    format!("name:{}", resolved.display_name.trim().to_ascii_lowercase())
}

fn buffer_or_apply_procs(
    paused: bool,
    pending_procs: &mut Option<Vec<ProcEntry>>,
    last_procs: &mut Vec<ProcEntry>,
    incoming: &[ProcEntry],
) -> bool {
    if paused {
        *pending_procs = Some(incoming.to_vec());
        false
    } else {
        *last_procs = incoming.to_vec();
        true
    }
}

fn apply_pause_toggle(
    paused_flag: &mut bool,
    pending_procs: &mut Option<Vec<ProcEntry>>,
    last_procs: &mut Vec<ProcEntry>,
    paused: bool,
) -> bool {
    *paused_flag = paused;
    if !paused {
        if let Some(buf) = pending_procs.take() {
            *last_procs = buf;
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_info::{AppResolver, ResolvedApp};

    #[test]
    fn pwa_split_scopes_merge_into_single_app_bucket() {
        let a = ResolvedApp {
            display_name: "ChatGPT".into(),
            icon: None,
            desktop_id: Some("chrome-chatgpt.desktop".into()),
        };
        let b = ResolvedApp {
            display_name: "ChatGPT".into(),
            icon: None,
            desktop_id: Some("chrome-chatgpt.desktop".into()),
        };
        assert_eq!(canonical_app_bucket_key(&a), canonical_app_bucket_key(&b));

        let c = ResolvedApp {
            display_name: "ChatGPT".into(),
            icon: None,
            desktop_id: None,
        };
        let d = ResolvedApp {
            display_name: "chatgpt".into(),
            icon: None,
            desktop_id: None,
        };
        assert_eq!(canonical_app_bucket_key(&c), canonical_app_bucket_key(&d));
    }

    #[test]
    fn unrelated_cgroup_not_misattributed_to_asusius() {
        let resolver = AppResolver::new();
        let res = resolver.resolve_app(
            "org.gnome.Ptyxis",
            Some("asusius-gui"),
            Some("/usr/bin/asusius-gui"),
            true,
        );
        if let Some(r) = res {
            assert_ne!(
                r.desktop_id.as_deref(),
                Some("io.github.hamzagouda.Asusius.desktop")
            );
        }
    }

    #[test]
    fn pause_toggle_buffers_incoming_snapshots_until_resumed() {
        let mut paused = false;
        let mut pending = None;
        let mut last = vec![ProcEntry {
            pid: 1,
            name: "init".into(),
            ..Default::default()
        }];
        assert!(!apply_pause_toggle(
            &mut paused,
            &mut pending,
            &mut last,
            true
        ));
        assert!(paused);

        let newer = [ProcEntry {
            pid: 42,
            name: "game".into(),
            ..Default::default()
        }];
        assert!(!buffer_or_apply_procs(
            paused,
            &mut pending,
            &mut last,
            &newer
        ));
        assert_eq!(last[0].pid, 1);
        assert_eq!(pending.as_ref().unwrap()[0].pid, 42);

        assert!(apply_pause_toggle(
            &mut paused,
            &mut pending,
            &mut last,
            false
        ));
        assert!(!paused);
        assert!(pending.is_none());
        assert_eq!(last[0].pid, 42);
    }

    #[test]
    fn idle_proc_cell_matches_zero_and_dash_values() {
        for v in ["0.0%", "0.0 %", "0 B/s", "0 B", "–"] {
            assert!(is_idle_proc_cell(v), "expected idle for {v:?}");
        }
        for v in ["0.1%", "1.2 MiB/s", "95.4 MiB", "firefox"] {
            assert!(!is_idle_proc_cell(v), "expected active for {v:?}");
        }
    }
}
