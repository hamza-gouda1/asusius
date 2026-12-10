// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Processes monitor page: Apps vs All Processes, search, sort, inspector, safe signal.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_sys::procs::ProcEntry;
use asusius_sys::sampler::AppMemoryRow;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    action_button, clear_listbox, confirm_dialog, esc, monitor_scroll_page, pill_label, PageContext,
};
use crate::runtime::{validate_signal_target, GuiCommand};
use crate::shell::PageWidget;
use crate::viewmodels::fmt_bytes;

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

pub struct ProcessesPage {
    root: gtk4::ScrolledWindow,
    apps_mode: Rc<Cell<bool>>,
    sort_col: Rc<Cell<ProcSortCol>>,
    search_text: Rc<RefCell<String>>,
    last_procs: Rc<RefCell<Vec<ProcEntry>>>,
    last_apps: Rc<RefCell<Vec<AppMemoryRow>>>,
    count_pill: gtk4::Label,
    list: gtk4::ListBox,
    ctx: PageContext,
}

impl ProcessesPage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);

        let search_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let search = gtk4::SearchEntry::new();
        search.set_placeholder_text(Some("Filter name, cmd, PID…"));
        search.set_hexpand(true);
        let count_pill = pill_label("0 items", "dim");
        search_row.append(&search);
        search_row.append(&count_pill);
        root_box.append(&search_row);

        let bar = gtk4::FlowBox::new();
        bar.set_selection_mode(gtk4::SelectionMode::None);
        bar.set_min_children_per_line(1);
        bar.set_max_children_per_line(4);
        bar.set_column_spacing(8);
        bar.set_row_spacing(6);

        let apps_btn = gtk4::ToggleButton::with_label("Apps");
        apps_btn.set_active(true);
        let all_btn = gtk4::ToggleButton::with_label("All");
        all_btn.set_tooltip_text(Some("All Processes"));
        all_btn.set_group(Some(&apps_btn));
        let mode_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        mode_box.add_css_class("linked");
        mode_box.append(&apps_btn);
        mode_box.append(&all_btn);
        bar.insert(&mode_box, -1);

        let sort_labels: Vec<&str> = ProcSortCol::ALL.iter().map(|s| s.label()).collect();
        let sort_dd = gtk4::DropDown::from_strings(&sort_labels);
        sort_dd.set_selected(0);
        bar.insert(&sort_dd, -1);
        root_box.append(&bar);

        let list = gtk4::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk4::SelectionMode::None);
        root_box.append(&list);

        let apps_mode = Rc::new(Cell::new(true));
        let sort_col = Rc::new(Cell::new(ProcSortCol::Cpu));
        let search_text = Rc::new(RefCell::new(String::new()));
        let last_procs = Rc::new(RefCell::new(Vec::new()));
        let last_apps = Rc::new(RefCell::new(Vec::new()));

        let page = Self {
            root: monitor_scroll_page(&root_box),
            apps_mode: Rc::clone(&apps_mode),
            sort_col: Rc::clone(&sort_col),
            search_text: Rc::clone(&search_text),
            last_procs: Rc::clone(&last_procs),
            last_apps: Rc::clone(&last_apps),
            count_pill: count_pill.clone(),
            list: list.clone(),
            ctx: ctx.clone(),
        };

        let trigger_rebuild = {
            let am = Rc::clone(&apps_mode);
            let sc = Rc::clone(&sort_col);
            let st = Rc::clone(&search_text);
            let lp = Rc::clone(&last_procs);
            let la = Rc::clone(&last_apps);
            let c = ctx;
            Rc::new(glib::clone!(
                #[weak]
                count_pill,
                #[weak]
                list,
                move || {
                    render_rows(
                        &list,
                        &count_pill,
                        &lp.borrow(),
                        &la.borrow(),
                        am.get(),
                        &st.borrow(),
                        sc.get(),
                        &c,
                    );
                }
            ))
        };

        let tr1 = Rc::clone(&trigger_rebuild);
        let am1 = Rc::clone(&apps_mode);
        apps_btn.connect_toggled(move |b| {
            if b.is_active() {
                am1.set(true);
                tr1();
            }
        });
        let tr2 = Rc::clone(&trigger_rebuild);
        let am2 = Rc::clone(&apps_mode);
        all_btn.connect_toggled(move |b| {
            if b.is_active() {
                am2.set(false);
                tr2();
            }
        });
        let tr3 = Rc::clone(&trigger_rebuild);
        let st3 = Rc::clone(&search_text);
        search.connect_search_changed(move |se| {
            *st3.borrow_mut() = se.text().to_string();
            tr3();
        });
        let tr4 = Rc::clone(&trigger_rebuild);
        let sc4 = Rc::clone(&sort_col);
        sort_dd.connect_selected_notify(move |dd| {
            let idx = dd.selected() as usize;
            if let Some(&col) = ProcSortCol::ALL.get(idx) {
                sc4.set(col);
                tr4();
            }
        });

        page
    }
}

#[allow(clippy::too_many_arguments)]
fn render_rows(
    list: &gtk4::ListBox,
    count_pill: &gtk4::Label,
    procs: &[ProcEntry],
    apps: &[AppMemoryRow],
    apps_mode: bool,
    query: &str,
    sort: ProcSortCol,
    ctx: &PageContext,
) {
    clear_listbox(list);
    if apps_mode {
        let rows = filter_and_sort_apps(apps, query, sort, 80);
        count_pill.set_text(&format!("{} apps", rows.len()));
        for app in rows {
            let row = adw::ActionRow::new();
            row.set_title(&esc(&app.app_id));
            let growth = app
                .growth_bytes
                .map(|g| {
                    if g >= 0 {
                        format!("+{}", fmt_bytes(g as u64))
                    } else {
                        format!("-{}", fmt_bytes((-g) as u64))
                    }
                })
                .unwrap_or_else(|| "0 B".into());
            row.set_subtitle(&esc(&format!("{} proc(s) · Δ {growth}", app.proc_count)));
            let mem_p = pill_label(&fmt_bytes(app.size_bytes), "ok");
            row.add_suffix(&mem_p);
            row.set_activatable(false);
            list.append(&row);
        }
    } else {
        let rows = filter_and_sort_procs(procs, query, sort, false, 80);
        count_pill.set_text(&format!("{} procs", rows.len()));
        for proc_item in rows {
            let row = adw::ActionRow::new();
            row.set_title(&esc(&proc_item.name));
            let sub = format!(
                "PID {} · PPID {} · State {} · {} thr · Swap {}",
                proc_item.pid,
                proc_item.ppid,
                proc_item.state,
                proc_item.threads,
                fmt_bytes(proc_item.swap_bytes.unwrap_or(0))
            );
            row.set_subtitle(&esc(&sub));
            row.add_suffix(&pill_label(&format!("{:.1}%", proc_item.cpu_pct), "dim"));
            row.add_suffix(&pill_label(&fmt_bytes(proc_item.rss_bytes), "ok"));
            row.set_activatable(true);
            let entry_cloned = proc_item.clone();
            let ctx_c = ctx.clone();
            row.connect_activated(move |_| show_proc_inspector(&entry_cloned, &ctx_c));
            list.append(&row);
        }
    }
}

fn show_proc_inspector(p: &ProcEntry, ctx: &PageContext) {
    let dlg = adw::Dialog::builder()
        .title(&p.name)
        .content_width(480)
        .content_height(420)
        .build();
    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
    vbox.set_margin_top(16);
    vbox.set_margin_bottom(16);
    vbox.set_margin_start(16);
    vbox.set_margin_end(16);

    let grp = adw::PreferencesGroup::new();
    grp.set_title("Process Inspector");
    for (k, v) in [
        ("PID / PPID", format!("{} / {}", p.pid, p.ppid)),
        (
            "UID / Threads / State",
            format!(
                "{} / {} / {}",
                p.uid.map(|u| u.to_string()).unwrap_or_else(|| "–".into()),
                p.threads,
                p.state
            ),
        ),
        ("CPU", format!("{:.2}%", p.cpu_pct)),
        ("Resident Memory (RSS)", fmt_bytes(p.rss_bytes)),
        ("Swap", fmt_bytes(p.swap_bytes.unwrap_or(0))),
        (
            "I/O Read / Write",
            format!(
                "{} / {}",
                fmt_bytes(p.io_read_bytes.unwrap_or(0)),
                fmt_bytes(p.io_write_bytes.unwrap_or(0))
            ),
        ),
        (
            "Unit / App",
            format!(
                "{} · {}",
                p.unit.as_deref().unwrap_or("–"),
                p.app.as_deref().unwrap_or("–")
            ),
        ),
        ("Command Line", p.cmdline.clone()),
    ] {
        let r = adw::ActionRow::new();
        r.set_title(&esc(k));
        r.set_subtitle(&esc(&v));
        r.set_subtitle_lines(0);
        grp.add(&r);
    }
    vbox.append(&grp);

    let allowed = validate_signal_target(p.pid, std::process::id()).is_ok();
    let btn_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    btn_box.set_halign(gtk4::Align::End);

    let term_btn = action_button("Terminate (SIGTERM)", "", None);
    term_btn.set_sensitive(allowed);
    let pid_t = p.pid;
    let start_t = p.start;
    let name_t = p.name.clone();
    let ctx_t = ctx.clone();
    let dlg_t = dlg.clone();
    term_btn.connect_clicked(move |_| {
        let hub = Rc::clone(&ctx_t.hub);
        let d = dlg_t.clone();
        confirm_dialog(
            &ctx_t.window,
            &format!("Terminate {name_t}?"),
            &format!("Send SIGTERM to PID {pid_t}."),
            "Terminate",
            false,
            move || {
                hub.send(GuiCommand::SignalProcess {
                    pid: pid_t,
                    starttime: start_t,
                    force_kill: false,
                });
                d.close();
            },
        );
    });

    let kill_btn = action_button("Force Kill (SIGKILL)", "destructive-action", None);
    kill_btn.set_sensitive(allowed);
    let pid_k = p.pid;
    let start_k = p.start;
    let name_k = p.name.clone();
    let ctx_k = ctx.clone();
    let dlg_k = dlg.clone();
    kill_btn.connect_clicked(move |_| {
        let hub = Rc::clone(&ctx_k.hub);
        let d = dlg_k.clone();
        confirm_dialog(
            &ctx_k.window,
            &format!("Force kill {name_k}?"),
            &format!("Send immediate SIGKILL to PID {pid_k}. Unsaved data may be lost."),
            "Force Kill",
            true,
            move || {
                hub.send(GuiCommand::SignalProcess {
                    pid: pid_k,
                    starttime: start_k,
                    force_kill: true,
                });
                d.close();
            },
        );
    });

    btn_box.append(&term_btn);
    btn_box.append(&kill_btn);
    vbox.append(&btn_box);

    let sc = gtk4::ScrolledWindow::new();
    sc.set_child(Some(&vbox));
    dlg.set_child(Some(&sc));
    dlg.present(Some(&ctx.window));
}

impl PageWidget for ProcessesPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_processes(&mut self, procs: &[ProcEntry], apps: &[AppMemoryRow]) {
        *self.last_procs.borrow_mut() = procs.to_vec();
        *self.last_apps.borrow_mut() = apps.to_vec();
        render_rows(
            &self.list,
            &self.count_pill,
            procs,
            apps,
            self.apps_mode.get(),
            &self.search_text.borrow(),
            self.sort_col.get(),
            &self.ctx,
        );
    }
}
