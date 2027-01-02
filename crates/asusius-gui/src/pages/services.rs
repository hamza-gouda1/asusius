// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Systemd services page at 100% parity with `f532e93:services.py`:
//! unclamped sortable 5-col `ColumnView`, System/User scope (default System),
//! Unit type & State dropdowns, zero row cap, all 5 actions with confirmations,
//! persistent inline `.svc-details` card, and 3-tick auto-refresh.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use asusius_sys::services::{
    refusal_reason, ServiceAction, ServiceDetails, ServiceScope, ServiceUnit,
};
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;

use crate::pages::{a11y_name, action_button, confirm_dialog, PageContext};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::fmt_bytes;

const REFRESH_TICKS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceFilter {
    All,
    Running,
    Failed,
    Enabled,
}

impl ServiceFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Running, Self::Failed, Self::Enabled];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Running => "Running",
            Self::Failed => "Failed",
            Self::Enabled => "Enabled",
        }
    }
}

pub fn filter_service_units<'a>(
    units: &'a [ServiceUnit],
    filter: ServiceFilter,
    query: &str,
    limit: usize,
) -> Vec<&'a ServiceUnit> {
    let q = query.trim().to_ascii_lowercase();
    let mut out: Vec<&'a ServiceUnit> = units
        .iter()
        .filter(|u| match filter {
            ServiceFilter::All => true,
            ServiceFilter::Running => u.active_state == "active",
            ServiceFilter::Failed => u.active_state == "failed",
            ServiceFilter::Enabled => {
                u.unit_file_state == "enabled" || u.unit_file_state == "enabled-runtime"
            }
        })
        .filter(|u| {
            q.is_empty()
                || u.name.to_ascii_lowercase().contains(&q)
                || u.description.to_ascii_lowercase().contains(&q)
        })
        .collect();
    out.truncate(limit);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnitKindFilter {
    Service,
    Timer,
    Socket,
    All,
}

impl UnitKindFilter {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Service, "Services"),
        (Self::Timer, "Timers"),
        (Self::Socket, "Sockets"),
        (Self::All, "All units"),
    ];

    fn matches(self, name: &str) -> bool {
        match self {
            Self::Service => name.ends_with(".service"),
            Self::Timer => name.ends_with(".timer"),
            Self::Socket => name.ends_with(".socket"),
            Self::All => true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StateFilterUi {
    All,
    Running,
    Failed,
    Stopped,
    Enabled,
}

impl StateFilterUi {
    const ALL: [(Self, &'static str); 5] = [
        (Self::All, "All states"),
        (Self::Running, "Running"),
        (Self::Failed, "Failed"),
        (Self::Stopped, "Stopped"),
        (Self::Enabled, "Enabled"),
    ];

    fn matches(self, u: &ServiceUnit) -> bool {
        match self {
            Self::All => true,
            Self::Running => u.active_state == "active",
            Self::Failed => u.active_state == "failed",
            Self::Stopped => u.active_state == "inactive",
            Self::Enabled => u.unit_file_state.starts_with("enabled"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SvcCol {
    Name,
    State,
    Enabled,
    Pid,
    Memory,
}

impl SvcCol {
    const ALL: [(Self, &'static str, i32); 5] = [
        (Self::Name, "Name", 0),
        (Self::State, "State", 11),
        (Self::Enabled, "Enabled", 9),
        (Self::Pid, "PID", 7),
        (Self::Memory, "Memory", 9),
    ];
}

fn format_state_symbol_text(u: &ServiceUnit) -> String {
    let label = u.state_text();
    match u.state_tone() {
        "err" => format!("× {label}"),
        "warn" => format!("• {label}"),
        _ => label,
    }
}

struct SvcRowData {
    unit: ServiceUnit,
    cells: HashMap<SvcCol, glib::WeakRef<gtk4::Label>>,
}

impl SvcRowData {
    fn text(&self, col: SvcCol) -> String {
        match col {
            SvcCol::Name => self.unit.name.clone(),
            SvcCol::State => format_state_symbol_text(&self.unit),
            SvcCol::Enabled => self.unit.enabled_text().to_string(),
            SvcCol::Pid => self
                .unit
                .main_pid
                .map(|p| p.to_string())
                .unwrap_or_default(),
            SvcCol::Memory => self.unit.memory_bytes.map(fmt_bytes).unwrap_or_default(),
        }
    }
}

type SharedSvcRow = Rc<RefCell<SvcRowData>>;

const OPS: [(ServiceAction, &str); 5] = [
    (ServiceAction::Start, "Start"),
    (ServiceAction::Stop, "Stop"),
    (ServiceAction::Restart, "Restart"),
    (ServiceAction::Enable, "Enable"),
    (ServiceAction::Disable, "Disable"),
];

fn op_label(action: ServiceAction) -> &'static str {
    OPS.iter()
        .find(|(a, _)| *a == action)
        .map(|(_, l)| *l)
        .unwrap_or("Run")
}

fn op_refusal(u: &ServiceUnit, action: ServiceAction) -> Option<String> {
    if let Some(why) = refusal_reason(u, action) {
        return Some(why);
    }
    match action {
        ServiceAction::Enable if u.unit_file_state == "enabled" => Some("already enabled".into()),
        ServiceAction::Disable if u.unit_file_state == "disabled" => {
            Some("already disabled".into())
        }
        ServiceAction::Start if u.active_state == "active" => Some("already running".into()),
        ServiceAction::Stop if matches!(u.active_state.as_str(), "inactive" | "failed") => {
            Some("not running".into())
        }
        _ => None,
    }
}

fn format_since(since_us: u64) -> Option<String> {
    if since_us == 0 {
        return None;
    }
    let secs = (since_us / 1_000_000) as i64;
    let dt = glib::DateTime::from_unix_local(secs).ok()?;
    dt.format("%a %d %b %H:%M").ok().map(|s| s.to_string())
}

fn sort_key_cmp(a: &ServiceUnit, b: &ServiceUnit, col: SvcCol, desc: bool) -> std::cmp::Ordering {
    let ord = match col {
        SvcCol::Name => a
            .name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase()),
        SvcCol::State => {
            let rank = |u: &ServiceUnit| match u.active_state.as_str() {
                "failed" => 0u8,
                "active" => 1,
                _ => 2,
            };
            rank(a).cmp(&rank(b)).then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
        }
        SvcCol::Enabled => a.unit_file_state.cmp(&b.unit_file_state).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        }),
        SvcCol::Pid => a.main_pid.unwrap_or(0).cmp(&b.main_pid.unwrap_or(0)),
        SvcCol::Memory => a
            .memory_bytes
            .unwrap_or(0)
            .cmp(&b.memory_bytes.unwrap_or(0)),
    };
    if desc {
        ord.reverse()
    } else {
        ord
    }
}

struct SvcPageInner {
    ctx: PageContext,
    scope: ServiceScope,
    kind_filter: UnitKindFilter,
    state_filter: StateFilterUi,
    query: String,
    units: Vec<ServiceUnit>,
    rows: HashMap<String, SharedSvcRow>,
    selected: Option<ServiceUnit>,
    extra_meta: Vec<String>,
    shown: bool,
    busy: bool,
    rebuilding: Rc<Cell<bool>>,
    ticks: u32,
    store: gio::ListStore,
    sel: gtk4::SingleSelection,
    cv: gtk4::ColumnView,
    cols: HashMap<SvcCol, gtk4::ColumnViewColumn>,
    kind_dd: gtk4::DropDown,
    state_dd: gtk4::DropDown,
    content_stack: gtk4::Stack,
    load_spinner: gtk4::Spinner,
    summary_row: gtk4::Box,
    summary: gtk4::Label,
    failed_btn: gtk4::Button,
    details_box: gtk4::Box,
    d_title: gtk4::Label,
    d_state: gtk4::Label,
    d_desc: gtk4::Label,
    d_meta: gtk4::Label,
    d_note: gtk4::Label,
    logs_exp: gtk4::Expander,
    logs_buf: gtk4::TextBuffer,
    op_btns: HashMap<ServiceAction, gtk4::Button>,
}

pub struct ServicesPage {
    root: gtk4::Box,
    inner: Rc<RefCell<SvcPageInner>>,
}

impl ServicesPage {
    pub fn new(ctx: PageContext) -> Self {
        let outer = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        outer.set_margin_top(16);
        outer.set_margin_bottom(12);
        outer.set_margin_start(16);
        outer.set_margin_end(16);

        let search = gtk4::SearchEntry::new();
        search.set_placeholder_text(Some("Filter by name, description or PID"));
        search.set_hexpand(true);
        outer.append(&search);

        let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let seg = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        seg.add_css_class("linked");
        let sys_btn = gtk4::ToggleButton::with_label("System");
        sys_btn.set_tooltip_text(Some("System units"));
        sys_btn.set_active(true);
        let user_btn = gtk4::ToggleButton::with_label("User");
        user_btn.set_tooltip_text(Some("User units"));
        user_btn.set_group(Some(&sys_btn));
        seg.append(&sys_btn);
        seg.append(&user_btn);
        bar.append(&seg);

        let kind_labels: Vec<&str> = UnitKindFilter::ALL.iter().map(|(_, l)| *l).collect();
        let kind_dd = gtk4::DropDown::from_strings(&kind_labels);
        kind_dd.set_valign(gtk4::Align::Center);
        kind_dd.set_hexpand(true);
        kind_dd.set_focusable(true);
        kind_dd.set_selected(0);
        bar.append(&kind_dd);

        let state_labels: Vec<&str> = StateFilterUi::ALL.iter().map(|(_, l)| *l).collect();
        let state_dd = gtk4::DropDown::from_strings(&state_labels);
        state_dd.set_valign(gtk4::Align::Center);
        state_dd.set_hexpand(true);
        state_dd.set_focusable(true);
        state_dd.set_selected(0);
        bar.append(&state_dd);
        outer.append(&bar);

        let summary_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let summary = gtk4::Label::new(Some("Loading systemd units…"));
        summary.add_css_class("section-caption");
        summary.add_css_class("numeric");
        summary.set_xalign(0.0);
        summary.set_hexpand(true);
        summary.set_wrap(true);
        summary.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        summary_row.append(&summary);

        let failed_btn = gtk4::Button::with_label("0 failed");
        failed_btn.add_css_class("pill");
        failed_btn.add_css_class("err");
        failed_btn.add_css_class("flat");
        failed_btn.add_css_class("numeric");
        failed_btn.set_valign(gtk4::Align::Center);
        failed_btn.set_visible(false);
        failed_btn.set_tooltip_text(Some("Filter to failed units"));
        summary_row.append(&failed_btn);
        outer.append(&summary_row);

        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let sel = gtk4::SingleSelection::new(Some(store.clone()));
        sel.set_autoselect(false);
        sel.set_can_unselect(true);

        let cv = gtk4::ColumnView::new(Some(sel.clone()));
        cv.set_show_row_separators(false);
        cv.set_reorderable(false);
        cv.add_css_class("proc-table");

        let mut cols = HashMap::new();
        for (scol, title, chars) in SvcCol::ALL {
            let fac = gtk4::SignalListItemFactory::new();
            fac.connect_setup(move |_, obj| {
                let Some(li) = obj.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let lab = gtk4::Label::new(None);
                match scol {
                    SvcCol::Name => {
                        lab.set_xalign(0.0);
                        lab.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                    }
                    SvcCol::State => {
                        lab.set_xalign(0.0);
                        lab.set_width_chars(chars);
                        lab.set_halign(gtk4::Align::Start);
                        lab.add_css_class("svc-state");
                    }
                    SvcCol::Pid | SvcCol::Memory => {
                        lab.set_xalign(1.0);
                        lab.set_width_chars(chars);
                        lab.add_css_class("numeric");
                    }
                    SvcCol::Enabled => {
                        lab.set_xalign(0.0);
                        lab.set_width_chars(chars);
                    }
                }
                li.set_child(Some(&lab));
            });
            fac.connect_bind(move |_, obj| {
                let Some(li) = obj.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let Some(boxed) = li.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let Some(lab) = li.child().and_downcast::<gtk4::Label>() else {
                    return;
                };
                let row_rc = boxed.borrow::<SharedSvcRow>().clone();
                let mut r = row_rc.borrow_mut();
                fill_cell(&lab, &r, scol);
                r.cells.insert(scol, lab.downgrade());
            });
            fac.connect_unbind(move |_, obj| {
                let Some(li) = obj.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let Some(boxed) = li.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let row_rc = boxed.borrow::<SharedSvcRow>().clone();
                row_rc.borrow_mut().cells.remove(&scol);
            });

            let col = gtk4::ColumnViewColumn::new(Some(title), Some(fac));
            col.set_resizable(true);
            let dummy = gtk4::CustomSorter::new(|_, _| gtk4::Ordering::Equal);
            col.set_sorter(Some(&dummy));
            if scol == SvcCol::Name {
                col.set_expand(true);
            }
            cv.append_column(&col);
            cols.insert(scol, col);
        }
        if let Some(name_col) = cols.get(&SvcCol::Name) {
            cv.sort_by_column(Some(name_col), gtk4::SortType::Ascending);
        }

        let sw = gtk4::ScrolledWindow::new();
        sw.set_vexpand(true);
        sw.set_overflow(gtk4::Overflow::Hidden);
        sw.set_focusable(false);
        sw.add_css_class("proc-frame");
        sw.set_child(Some(&cv));

        let loading_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        loading_box.add_css_class("proc-frame");
        loading_box.set_vexpand(true);
        loading_box.set_valign(gtk4::Align::Fill);
        let load_inner = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        load_inner.set_halign(gtk4::Align::Center);
        load_inner.set_valign(gtk4::Align::Center);
        load_inner.set_vexpand(true);
        let load_spinner = gtk4::Spinner::new();
        load_spinner.set_spinning(false);
        let load_lbl = gtk4::Label::new(Some("Loading systemd units…"));
        load_lbl.add_css_class("dim-label");
        load_inner.append(&load_spinner);
        load_inner.append(&load_lbl);
        loading_box.append(&load_inner);

        let content_stack = gtk4::Stack::new();
        content_stack.set_transition_type(gtk4::StackTransitionType::Crossfade);
        content_stack.set_transition_duration(140);
        content_stack.set_vexpand(true);
        content_stack.add_named(&sw, Some("list"));
        content_stack.add_named(&loading_box, Some("loading"));
        content_stack.set_visible_child_name("list");
        outer.append(&content_stack);

        // Persistent inline .svc-details card
        let details_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        details_box.add_css_class("svc-details");
        details_box.set_visible(false);

        let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        let d_title = gtk4::Label::new(None);
        d_title.add_css_class("svc-details-title");
        d_title.set_xalign(0.0);
        d_title.set_hexpand(true);
        d_title.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        d_title.set_selectable(true);
        top.append(&d_title);

        let d_state = gtk4::Label::new(None);
        d_state.add_css_class("svc-state");
        d_state.set_xalign(0.5);
        d_state.set_valign(gtk4::Align::Center);
        top.append(&d_state);
        details_box.append(&top);

        let d_desc = gtk4::Label::new(None);
        d_desc.set_xalign(0.0);
        d_desc.set_wrap(true);
        d_desc.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        d_desc.set_selectable(true);
        details_box.append(&d_desc);

        let d_meta = gtk4::Label::new(None);
        d_meta.add_css_class("section-caption");
        d_meta.add_css_class("numeric");
        d_meta.set_xalign(0.0);
        d_meta.set_wrap(true);
        d_meta.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        d_meta.set_selectable(true);
        details_box.append(&d_meta);

        let acts = gtk4::FlowBox::new();
        acts.set_selection_mode(gtk4::SelectionMode::None);
        acts.set_max_children_per_line(6);
        acts.set_column_spacing(6);
        acts.set_row_spacing(6);
        acts.set_homogeneous(false);
        let mut op_btns = HashMap::new();
        for (op, lbl) in OPS {
            let b = gtk4::Button::with_label(lbl);
            if op == ServiceAction::Stop {
                b.add_css_class("destructive-action");
            }
            acts.insert(&b, -1);
            if let Some(child) = b.parent() {
                child.set_focusable(false);
            }
            op_btns.insert(op, b);
        }
        details_box.append(&acts);

        let d_note = gtk4::Label::new(None);
        d_note.add_css_class("section-caption");
        d_note.set_xalign(0.0);
        d_note.set_wrap(true);
        d_note.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
        d_note.set_visible(false);
        details_box.append(&d_note);

        let logs_exp = gtk4::Expander::new(Some("Recent logs"));
        logs_exp.set_expanded(false);
        let logs_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        let logs_hdr = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let logs_hint = gtk4::Label::new(Some("Latest journal entries (last 80 lines)"));
        logs_hint.add_css_class("section-caption");
        logs_hint.set_xalign(0.0);
        logs_hint.set_hexpand(true);
        let logs_refresh = action_button("Refresh", "flat", Some("view-refresh-symbolic"));
        a11y_name(&logs_refresh, "Refresh unit logs");
        logs_hdr.append(&logs_hint);
        logs_hdr.append(&logs_refresh);
        logs_box.append(&logs_hdr);

        let logs_view = gtk4::TextView::new();
        logs_view.set_editable(false);
        logs_view.set_cursor_visible(false);
        logs_view.set_monospace(true);
        logs_view.set_wrap_mode(gtk4::WrapMode::WordChar);
        logs_view.set_top_margin(6);
        logs_view.set_bottom_margin(6);
        logs_view.set_left_margin(8);
        logs_view.set_right_margin(8);
        let logs_buf = logs_view.buffer();
        let logs_sc = gtk4::ScrolledWindow::new();
        logs_sc.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        logs_sc.set_min_content_height(150);
        logs_sc.set_max_content_height(180);
        logs_sc.set_focusable(false);
        logs_sc.set_child(Some(&logs_view));
        logs_box.append(&logs_sc);
        logs_exp.set_child(Some(&logs_box));
        details_box.append(&logs_exp);

        outer.append(&details_box);

        let inner = Rc::new(RefCell::new(SvcPageInner {
            ctx,
            scope: ServiceScope::System,
            kind_filter: UnitKindFilter::Service,
            state_filter: StateFilterUi::All,
            query: String::new(),
            units: Vec::new(),
            rows: HashMap::new(),
            selected: None,
            extra_meta: Vec::new(),
            shown: false,
            busy: false,
            rebuilding: Rc::new(Cell::new(false)),
            ticks: 0,
            store,
            sel: sel.clone(),
            cv: cv.clone(),
            cols,
            kind_dd: kind_dd.clone(),
            state_dd: state_dd.clone(),
            content_stack,
            load_spinner,
            summary_row,
            summary,
            failed_btn: failed_btn.clone(),
            details_box,
            d_title,
            d_state,
            d_desc,
            d_meta,
            d_note,
            logs_exp: logs_exp.clone(),
            logs_buf: logs_buf.clone(),
            op_btns: op_btns.clone(),
        }));

        // Wire controls with weak refs
        {
            let w = Rc::downgrade(&inner);
            search.connect_search_changed(move |se| {
                if let Some(rc) = w.upgrade() {
                    rc.borrow_mut().query = se.text().to_string();
                    rebuild_services(&rc);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            sys_btn.connect_toggled(move |b| {
                if b.is_active() {
                    if let Some(rc) = w.upgrade() {
                        switch_scope(&rc, ServiceScope::System);
                    }
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            user_btn.connect_toggled(move |b| {
                if b.is_active() {
                    if let Some(rc) = w.upgrade() {
                        switch_scope(&rc, ServiceScope::User);
                    }
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            kind_dd.connect_selected_notify(move |dd| {
                if let Some(rc) = w.upgrade() {
                    if let Some(&(k, _)) = UnitKindFilter::ALL.get(dd.selected() as usize) {
                        rc.borrow_mut().kind_filter = k;
                        rebuild_services(&rc);
                    }
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            state_dd.connect_selected_notify(move |dd| {
                if let Some(rc) = w.upgrade() {
                    if let Some(&(s, _)) = StateFilterUi::ALL.get(dd.selected() as usize) {
                        rc.borrow_mut().state_filter = s;
                        rebuild_services(&rc);
                    }
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            failed_btn.connect_clicked(move |_| {
                if let Some(rc) = w.upgrade() {
                    let (cur_filter, state_dd) = {
                        let st = rc.borrow();
                        (st.state_filter, st.state_dd.clone())
                    };
                    let next_idx = if cur_filter == StateFilterUi::Failed {
                        0u32 // All
                    } else {
                        2u32 // Failed
                    };
                    state_dd.set_selected(next_idx);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            if let Some(sorter) = cv.sorter() {
                sorter.connect_changed(move |_, _| {
                    if let Some(rc) = w.upgrade() {
                        rebuild_services(&rc);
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
        for (op, btn) in op_btns {
            let w = Rc::downgrade(&inner);
            btn.connect_clicked(move |_| {
                if let Some(rc) = w.upgrade() {
                    ask_service_action(&rc, op);
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            logs_exp.connect_expanded_notify(move |exp| {
                if exp.is_expanded() {
                    if let Some(rc) = w.upgrade() {
                        fetch_selected_logs(&rc);
                    }
                }
            });
        }
        {
            let w = Rc::downgrade(&inner);
            logs_refresh.connect_clicked(move |_| {
                if let Some(rc) = w.upgrade() {
                    fetch_selected_logs(&rc);
                }
            });
        }

        Self { root: outer, inner }
    }
}

fn fill_cell(lab: &gtk4::Label, row: &SvcRowData, col: SvcCol) {
    let txt = row.text(col);
    if lab.text() != txt {
        lab.set_label(&txt);
    }
    if col == SvcCol::State {
        let tone = row.unit.state_tone();
        for cls in ["ok", "err", "warn", "dim"] {
            if cls == tone {
                lab.add_css_class(cls);
            } else {
                lab.remove_css_class(cls);
            }
        }
    } else if col == SvcCol::Name {
        let tip = if row.unit.description.is_empty() {
            &row.unit.name
        } else {
            &row.unit.description
        };
        lab.set_tooltip_text(Some(tip));
    }
}

fn active_sort(st: &SvcPageInner) -> (SvcCol, bool) {
    let Some(sorter) = st.cv.sorter().and_downcast::<gtk4::ColumnViewSorter>() else {
        return (SvcCol::Name, false);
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
        .unwrap_or(SvcCol::Name);
    let desc = sorter.primary_sort_order() == gtk4::SortType::Descending;
    (col, desc)
}

fn trigger_fetch(rc: &Rc<RefCell<SvcPageInner>>) {
    let (busy, shown, scope, empty, content_stack, spinner, summary, hub) = {
        let st = rc.borrow();
        (
            st.busy,
            st.shown,
            st.scope,
            st.units.is_empty(),
            st.content_stack.clone(),
            st.load_spinner.clone(),
            st.summary.clone(),
            Rc::clone(&st.ctx.hub),
        )
    };
    if busy || !shown {
        return;
    }
    rc.borrow_mut().busy = true;
    if empty {
        content_stack.set_visible_child_name("loading");
        spinner.set_spinning(true);
        summary.set_text("Reading systemd units…");
    }
    hub.send(GuiCommand::FetchServices(scope));
}

fn switch_scope(rc: &Rc<RefCell<SvcPageInner>>, new_scope: ServiceScope) {
    let (
        changed,
        rebuilding,
        store,
        sel,
        load_spinner,
        content_stack,
        details_box,
        logs_exp,
        logs_buf,
    ) = {
        let mut st = rc.borrow_mut();
        if st.scope == new_scope && !st.units.is_empty() {
            return;
        }
        st.scope = new_scope;
        st.busy = false;
        st.rows.clear();
        st.rows.shrink_to_fit();
        st.units.clear();
        st.units.shrink_to_fit();
        st.selected = None;
        st.extra_meta.clear();
        st.extra_meta.shrink_to_fit();
        (
            true,
            Rc::clone(&st.rebuilding),
            st.store.clone(),
            st.sel.clone(),
            st.load_spinner.clone(),
            st.content_stack.clone(),
            st.details_box.clone(),
            st.logs_exp.clone(),
            st.logs_buf.clone(),
        )
    };
    load_spinner.set_spinning(false);
    content_stack.set_visible_child_name("list");
    rebuilding.set(true);
    let freeze = sel.freeze_notify();
    sel.set_selected(gtk4::INVALID_LIST_POSITION);
    store.remove_all();
    drop(freeze);
    rebuilding.set(false);
    logs_exp.set_expanded(false);
    logs_buf.set_text("");
    details_box.set_visible(false);
    if changed {
        trigger_fetch(rc);
    }
}

fn rebuild_services(rc: &Rc<RefCell<SvcPageInner>>) {
    let (units, kind_filter, state_filter, query, scope, sort_col, sort_desc, sel_name_before) = {
        let st = rc.borrow();
        let (sc, sd) = active_sort(&st);
        (
            st.units.clone(),
            st.kind_filter,
            st.state_filter,
            st.query.trim().to_ascii_lowercase(),
            st.scope,
            sc,
            sd,
            st.selected.as_ref().map(|u| u.name.clone()),
        )
    };

    let kind_units: Vec<&ServiceUnit> = units
        .iter()
        .filter(|u| kind_filter.matches(&u.name))
        .collect();
    let all_total = kind_units.len();
    let all_running = kind_units
        .iter()
        .filter(|u| u.active_state == "active")
        .count();
    let all_failed = kind_units
        .iter()
        .filter(|u| u.active_state == "failed")
        .count();

    let mut visible: Vec<&ServiceUnit> = kind_units
        .into_iter()
        .filter(|u| state_filter.matches(u))
        .filter(|u| {
            query.is_empty()
                || u.name.to_ascii_lowercase().contains(&query)
                || u.description.to_ascii_lowercase().contains(&query)
                || u.main_pid.is_some_and(|p| p.to_string() == query)
        })
        .collect();
    visible.sort_by(|a, b| sort_key_cmp(a, b, sort_col, sort_desc));

    let shown_count = visible.len();
    let new_names: Vec<String> = visible.iter().map(|u| u.name.clone()).collect();

    let mut st = rc.borrow_mut();
    let old_names: Vec<String> = (0..st.store.n_items())
        .filter_map(|i| {
            let obj = st.store.item(i)?;
            let boxed = obj.downcast_ref::<glib::BoxedAnyObject>()?;
            let name = boxed.borrow::<SharedSvcRow>().borrow().unit.name.clone();
            Some(name)
        })
        .collect();

    let mut cells_to_update: Vec<(gtk4::Label, SharedSvcRow, SvcCol)> = Vec::new();
    let mut pending_splice: Option<(Vec<glib::BoxedAnyObject>, u32)> = None;
    if new_names == old_names {
        for u in &visible {
            if let Some(row_rc) = st.rows.get(&u.name).cloned() {
                let mut r = row_rc.borrow_mut();
                r.unit = (*u).clone();
                for (&col, weak_lbl) in &r.cells {
                    if let Some(lbl) = weak_lbl.upgrade() {
                        cells_to_update.push((lbl, Rc::clone(&row_rc), col));
                    }
                }
            }
        }
    } else {
        let mut new_rows: HashMap<String, SharedSvcRow> = HashMap::with_capacity(visible.len());
        let mut objs: Vec<glib::BoxedAnyObject> = Vec::with_capacity(visible.len());
        for u in &visible {
            let row_rc = if let Some(existing) = st.rows.get(&u.name) {
                existing.borrow_mut().unit = (*u).clone();
                Rc::clone(existing)
            } else {
                Rc::new(RefCell::new(SvcRowData {
                    unit: (*u).clone(),
                    cells: HashMap::new(),
                }))
            };
            new_rows.insert(u.name.clone(), Rc::clone(&row_rc));
            objs.push(glib::BoxedAnyObject::new(row_rc));
        }
        st.rows = new_rows;
        let target_pos = sel_name_before
            .as_ref()
            .and_then(|sn| new_names.iter().position(|n| n == sn))
            .map(|p| p as u32)
            .unwrap_or(gtk4::INVALID_LIST_POSITION);
        pending_splice = Some((objs, target_pos));
    }

    let shown_txt = if shown_count != all_total {
        format!("{shown_count} shown of {all_total}")
    } else {
        format!("{all_total} unit{}", if all_total == 1 { "" } else { "s" })
    };
    st.load_spinner.set_spinning(false);
    st.content_stack.set_visible_child_name("list");
    st.summary.set_text(&format!(
        "{shown_txt} · {all_running} running · {} units",
        scope.as_str()
    ));
    if all_failed > 0 {
        st.failed_btn.set_label(&format!("{all_failed} failed"));
        st.failed_btn
            .set_tooltip_text(Some(if state_filter == StateFilterUi::Failed {
                "Show all states"
            } else {
                "Filter to failed units"
            }));
        st.failed_btn.set_visible(true);
    } else {
        st.failed_btn.set_visible(false);
    }

    let refreshed_sel =
        sel_name_before.and_then(|sn| st.rows.get(&sn).map(|r| r.borrow().unit.clone()));
    st.selected = refreshed_sel.clone();
    let rebuilding = Rc::clone(&st.rebuilding);
    let store = st.store.clone();
    let sel = st.sel.clone();
    let details_box = st.details_box.clone();
    drop(st);

    if let Some((objs, target_pos)) = pending_splice {
        rebuilding.set(true);
        let freeze = sel.freeze_notify();
        store.splice(0, store.n_items(), &objs);
        sel.set_selected(target_pos);
        drop(freeze);
        rebuilding.set(false);
    }

    for (lbl, row_rc, col) in cells_to_update {
        fill_cell(&lbl, &row_rc.borrow(), col);
    }

    if let Some(ref u) = refreshed_sel {
        render_details(rc, u, false);
    } else {
        details_box.set_visible(false);
    }
}

fn fetch_selected_logs(rc: &Rc<RefCell<SvcPageInner>>) {
    let (sel, buf, hub) = {
        let st = rc.borrow();
        (
            st.selected.clone(),
            st.logs_buf.clone(),
            Rc::clone(&st.ctx.hub),
        )
    };
    let Some(unit) = sel else {
        return;
    };
    buf.set_text("Loading logs…");
    hub.send(GuiCommand::FetchServiceLogs { unit, lines: 80 });
}

fn on_selection_changed(rc: &Rc<RefCell<SvcPageInner>>) {
    if rc.borrow().rebuilding.get() {
        return;
    }
    let (item_unit, prev_name, details_box, logs_exp, logs_buf) = {
        let st = rc.borrow();
        let unit = st
            .sel
            .selected_item()
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|b| b.borrow::<SharedSvcRow>().borrow().unit.clone());
        (
            unit,
            st.selected.as_ref().map(|u| u.name.clone()),
            st.details_box.clone(),
            st.logs_exp.clone(),
            st.logs_buf.clone(),
        )
    };
    let Some(u) = item_unit else {
        let mut st = rc.borrow_mut();
        st.selected = None;
        st.extra_meta.clear();
        drop(st);
        logs_exp.set_expanded(false);
        logs_buf.set_text("");
        details_box.set_visible(false);
        return;
    };
    if prev_name.as_deref() != Some(u.name.as_str()) {
        {
            let mut st = rc.borrow_mut();
            st.selected = Some(u.clone());
            st.extra_meta.clear();
        }
        logs_exp.set_expanded(false);
        logs_buf.set_text("");
        render_details(rc, &u, true);
    }
}

fn render_details(rc: &Rc<RefCell<SvcPageInner>>, u: &ServiceUnit, fetch: bool) {
    let (details_box, d_title, d_state, d_desc, d_meta, d_note, op_btns, extra_meta, hub) = {
        let st = rc.borrow();
        (
            st.details_box.clone(),
            st.d_title.clone(),
            st.d_state.clone(),
            st.d_desc.clone(),
            st.d_meta.clone(),
            st.d_note.clone(),
            st.op_btns.clone(),
            st.extra_meta.clone(),
            Rc::clone(&st.ctx.hub),
        )
    };

    details_box.set_visible(true);
    d_title.set_label(&u.name);
    d_title.set_tooltip_text(Some(&u.name));

    d_state.set_label(&format_state_symbol_text(u));
    let tone = u.state_tone();
    for cls in ["ok", "err", "warn", "dim"] {
        if cls == tone {
            d_state.add_css_class(cls);
        } else {
            d_state.remove_css_class(cls);
        }
    }

    if u.description.trim().is_empty() {
        d_desc.set_visible(false);
        d_desc.set_label("");
    } else {
        d_desc.set_visible(true);
        d_desc.set_label(&u.description);
    }

    let mut meta = vec![
        format!("{} ({})", u.active_state, u.sub_state),
        u.enabled_text().to_string(),
    ];
    if let Some(pid) = u.main_pid {
        meta.push(format!("PID {pid}"));
    }
    if let Some(mem) = u.memory_bytes {
        meta.push(fmt_bytes(mem));
    }
    if !u.path.is_empty() {
        meta.push(u.path.clone());
    }
    if !fetch {
        meta.extend(extra_meta);
    }
    d_meta.set_label(&meta.join(" · "));

    let mut any_allowed = false;
    let mut stop_why = None;
    for (op, lbl) in OPS {
        let why = op_refusal(u, op);
        if op == ServiceAction::Stop {
            stop_why = why.clone();
        }
        if why.is_none() {
            any_allowed = true;
        }
        if let Some(b) = op_btns.get(&op) {
            b.set_sensitive(why.is_none());
            b.set_tooltip_text(Some(why.as_deref().unwrap_or(&format!("{lbl} {}", u.name))));
        }
    }

    let mut notes = Vec::new();
    if let Some(ref crit) = stop_why {
        if crit.contains("core part") {
            notes.push(format!("Protected: {crit}."));
        }
    }
    if u.scope == ServiceScope::System && any_allowed {
        notes.push("System units ask for your password (polkit).".into());
    }
    let note_txt = notes.join(" ");
    d_note.set_label(&note_txt);
    d_note.set_visible(!note_txt.is_empty());

    if fetch {
        hub.send(GuiCommand::FetchServiceDetails(u.clone()));
    }
}

fn ask_service_action(rc: &Rc<RefCell<SvcPageInner>>, action: ServiceAction) {
    let (u_opt, ctx) = {
        let st = rc.borrow();
        (st.selected.clone(), st.ctx.clone())
    };
    let Some(u) = u_opt else {
        return;
    };
    if let Some(why) = op_refusal(&u, action) {
        (ctx.toast)(&format!("{}: {why}", u.name));
        return;
    }

    let lbl = op_label(action);
    let effect = match action {
        ServiceAction::Start => "starts it now.",
        ServiceAction::Stop => "stops it now; anything that depends on it stops too.",
        ServiceAction::Restart => "stops and starts it again.",
        ServiceAction::Enable => {
            "makes it start automatically (at boot, or at login for user units)."
        }
        ServiceAction::Disable => {
            "stops it from starting automatically; it keeps running until stopped."
        }
    };
    let mut body = format!("{lbl} {} {effect}", u.name);
    if u.scope == ServiceScope::System {
        body.push_str("\n\nsystemd asks for your password.");
    }
    let destructive = matches!(action, ServiceAction::Stop | ServiceAction::Disable);
    let hub = Rc::clone(&ctx.hub);
    let u_send = u.clone();
    confirm_dialog(
        &ctx.window,
        &format!("{lbl} {}?", u.name),
        &body,
        lbl,
        destructive,
        move || {
            hub.send(GuiCommand::ServiceAction {
                scope: u_send.scope,
                unit: u_send.clone(),
                action,
            });
        },
    );
}

fn apply_service_details(rc: &Rc<RefCell<SvcPageInner>>, name: &str, details: &ServiceDetails) {
    let sel_unit = {
        let mut st = rc.borrow_mut();
        let Some(sel) = st.selected.clone() else {
            return;
        };
        if sel.name != name {
            return;
        }
        let mut extra = Vec::new();
        if let Some(mp) = details.main_pid {
            if Some(mp) != sel.main_pid {
                extra.push(format!("Main PID {mp}"));
            }
        }
        if let Some(since_str) = format_since(details.since_us) {
            extra.push(format!("since {since_str}"));
        }
        if let Some(ref frag) = details.fragment {
            if frag != &sel.path {
                extra.push(frag.clone());
            }
        }
        st.extra_meta = extra;
        sel
    };
    render_details(rc, &sel_unit, false);
}

impl PageWidget for ServicesPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        {
            let mut st = self.inner.borrow_mut();
            st.shown = true;
            st.ticks = 0;
        }
        trigger_fetch(&self.inner);
    }

    fn on_hidden(&mut self) {
        let (rebuilding, store, sel, load_spinner, content_stack, logs_exp, logs_buf, details_box) = {
            let mut st = self.inner.borrow_mut();
            st.shown = false;
            st.busy = false;
            st.rows.clear();
            st.rows.shrink_to_fit();
            st.units.clear();
            st.units.shrink_to_fit();
            st.selected = None;
            st.extra_meta.clear();
            st.extra_meta.shrink_to_fit();
            (
                Rc::clone(&st.rebuilding),
                st.store.clone(),
                st.sel.clone(),
                st.load_spinner.clone(),
                st.content_stack.clone(),
                st.logs_exp.clone(),
                st.logs_buf.clone(),
                st.details_box.clone(),
            )
        };
        load_spinner.set_spinning(false);
        content_stack.set_visible_child_name("list");
        rebuilding.set(true);
        let freeze = sel.freeze_notify();
        sel.set_selected(gtk4::INVALID_LIST_POSITION);
        store.remove_all();
        drop(freeze);
        rebuilding.set(false);
        logs_exp.set_expanded(false);
        logs_buf.set_text("");
        details_box.set_visible(false);
    }

    fn on_telemetry(&mut self, _snap: &asusius_sys::sampler::TelemetrySnapshot, _temp_unit: &str) {
        let should_refresh = {
            let mut st = self.inner.borrow_mut();
            if !st.shown {
                return;
            }
            st.ticks = st.ticks.saturating_add(1);
            st.ticks.is_multiple_of(REFRESH_TICKS)
        };
        if should_refresh {
            trigger_fetch(&self.inner);
        }
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::ServicesLoaded { scope, units } => {
                let (cur_scope, shown, spinner, summary, ctx) = {
                    let mut st = self.inner.borrow_mut();
                    st.busy = false;
                    (
                        st.scope,
                        st.shown,
                        st.load_spinner.clone(),
                        st.summary.clone(),
                        st.ctx.clone(),
                    )
                };
                if *scope != cur_scope || !shown {
                    return;
                }
                match units {
                    Ok(list) => {
                        self.inner.borrow_mut().units = list.clone();
                        rebuild_services(&self.inner);
                    }
                    Err(err) => {
                        spinner.set_spinning(false);
                        self.inner
                            .borrow()
                            .content_stack
                            .set_visible_child_name("list");
                        summary.set_label(&format!(
                            "The {} unit list could not be read from systemd. Try switching the scope or pressing Ctrl+R.",
                            cur_scope.as_str()
                        ));
                        summary.set_tooltip_text(Some(err));
                        (ctx.toast)(err);
                    }
                }
            }
            GuiEvent::ServiceDetailsLoaded { name, details } => {
                apply_service_details(&self.inner, name, details);
            }
            GuiEvent::ServiceLogsLoaded {
                name,
                scope,
                result,
            } => {
                let st = self.inner.borrow();
                let matches = st
                    .selected
                    .as_ref()
                    .is_some_and(|u| u.name == *name && u.scope == *scope);
                if matches {
                    match result {
                        Ok(txt) => st.logs_buf.set_text(txt),
                        Err(e) => st
                            .logs_buf
                            .set_text(&format!("Could not read journal logs: {e}")),
                    }
                }
            }
            _ => {}
        }
    }

    fn on_breakpoint(&mut self, level: u8) {
        let (cols, kind_dd, summary_row, failed_btn) = {
            let st = self.inner.borrow();
            (
                st.cols.clone(),
                st.kind_dd.clone(),
                st.summary_row.clone(),
                st.failed_btn.clone(),
            )
        };
        summary_row.set_orientation(if level >= 2 {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        });
        summary_row.set_spacing(if level >= 2 { 4 } else { 8 });
        failed_btn.set_halign(if level >= 2 {
            gtk4::Align::Start
        } else {
            gtk4::Align::End
        });
        if let Some(c) = cols.get(&SvcCol::Enabled) {
            c.set_visible(level < 2);
        }
        if let Some(c) = cols.get(&SvcCol::Pid) {
            c.set_visible(level < 3);
        }
        kind_dd.set_visible(level < 3);
    }

    fn on_refresh(&mut self) {
        trigger_fetch(&self.inner);
    }
}

impl Drop for ServicesPage {
    fn drop(&mut self) {
        let (rebuilding, sel, cv, store) = {
            let mut st = self.inner.borrow_mut();
            st.shown = false;
            st.busy = false;
            st.rows.clear();
            st.units.clear();
            st.extra_meta.clear();
            (
                Rc::clone(&st.rebuilding),
                st.sel.clone(),
                st.cv.clone(),
                st.store.clone(),
            )
        };
        rebuilding.set(true);
        let freeze = sel.freeze_notify();
        cv.set_model(None::<&gtk4::SelectionModel>);
        store.remove_all();
        drop(freeze);
        rebuilding.set(false);
    }
}
