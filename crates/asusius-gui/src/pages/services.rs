// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Systemd services page (User & System scopes, filtering, safe actions, details dialog).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusius_sys::services::{refusal_reason, ServiceAction, ServiceScope, ServiceUnit};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    action_button, clear_listbox, confirm_dialog, esc, monitor_scroll_page, pill_label, PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::fmt_bytes;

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

pub struct ServicesPage {
    root: gtk4::ScrolledWindow,
    scope: Rc<Cell<ServiceScope>>,
    filter: Rc<Cell<ServiceFilter>>,
    query: Rc<RefCell<String>>,
    units_user: Rc<RefCell<Vec<ServiceUnit>>>,
    units_system: Rc<RefCell<Vec<ServiceUnit>>>,
    status_pill: gtk4::Label,
    list: gtk4::ListBox,
    ctx: PageContext,
}

impl ServicesPage {
    pub fn new(ctx: PageContext) -> Self {
        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 12);

        let search_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        let search = gtk4::SearchEntry::new();
        search.set_placeholder_text(Some("Search systemd units…"));
        search.set_hexpand(true);
        let status_pill = pill_label("Loading…", "dim");
        search_row.append(&search);
        search_row.append(&status_pill);
        root_box.append(&search_row);

        let bar = gtk4::FlowBox::new();
        bar.set_selection_mode(gtk4::SelectionMode::None);
        bar.set_min_children_per_line(1);
        bar.set_max_children_per_line(4);
        bar.set_column_spacing(8);
        bar.set_row_spacing(6);

        let user_btn = gtk4::ToggleButton::with_label("User");
        user_btn.set_active(true);
        let sys_btn = gtk4::ToggleButton::with_label("System");
        sys_btn.set_group(Some(&user_btn));
        let scope_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        scope_box.add_css_class("linked");
        scope_box.append(&user_btn);
        scope_box.append(&sys_btn);
        bar.insert(&scope_box, -1);

        let f_labels: Vec<&str> = ServiceFilter::ALL.iter().map(|f| f.label()).collect();
        let f_dd = gtk4::DropDown::from_strings(&f_labels);
        bar.insert(&f_dd, -1);

        let refresh_btn = action_button("Refresh", "", Some("view-refresh-symbolic"));
        bar.insert(&refresh_btn, -1);
        root_box.append(&bar);

        let list = gtk4::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk4::SelectionMode::None);
        root_box.append(&list);

        let scope = Rc::new(Cell::new(ServiceScope::User));
        let filter = Rc::new(Cell::new(ServiceFilter::All));
        let query = Rc::new(RefCell::new(String::new()));
        let units_user = Rc::new(RefCell::new(Vec::new()));
        let units_system = Rc::new(RefCell::new(Vec::new()));

        let page = Self {
            root: monitor_scroll_page(&root_box),
            scope: Rc::clone(&scope),
            filter: Rc::clone(&filter),
            query: Rc::clone(&query),
            units_user: Rc::clone(&units_user),
            units_system: Rc::clone(&units_system),
            status_pill: status_pill.clone(),
            list: list.clone(),
            ctx: ctx.clone(),
        };

        let redraw = {
            let sc = Rc::clone(&scope);
            let fl = Rc::clone(&filter);
            let qr = Rc::clone(&query);
            let uu = Rc::clone(&units_user);
            let us = Rc::clone(&units_system);
            let cx = ctx.clone();
            Rc::new(glib::clone!(
                #[weak]
                status_pill,
                #[weak]
                list,
                move || {
                    let cur_scope = sc.get();
                    let list_ref = if cur_scope == ServiceScope::User {
                        uu.borrow()
                    } else {
                        us.borrow()
                    };
                    render_units(&list, &status_pill, &list_ref, fl.get(), &qr.borrow(), &cx);
                }
            ))
        };

        let rd1 = Rc::clone(&redraw);
        let sc1 = Rc::clone(&scope);
        let ctx1 = ctx.clone();
        user_btn.connect_toggled(move |b| {
            if b.is_active() {
                sc1.set(ServiceScope::User);
                ctx1.hub.send(GuiCommand::FetchServices(ServiceScope::User));
                rd1();
            }
        });

        let rd2 = Rc::clone(&redraw);
        let sc2 = Rc::clone(&scope);
        let ctx2 = ctx.clone();
        sys_btn.connect_toggled(move |b| {
            if b.is_active() {
                sc2.set(ServiceScope::System);
                ctx2.hub
                    .send(GuiCommand::FetchServices(ServiceScope::System));
                rd2();
            }
        });

        let rd3 = Rc::clone(&redraw);
        let q3 = Rc::clone(&query);
        search.connect_search_changed(move |se| {
            *q3.borrow_mut() = se.text().to_string();
            rd3();
        });

        let rd4 = Rc::clone(&redraw);
        let f4 = Rc::clone(&filter);
        f_dd.connect_selected_notify(move |dd| {
            if let Some(&f) = ServiceFilter::ALL.get(dd.selected() as usize) {
                f4.set(f);
                rd4();
            }
        });

        let sc_r = Rc::clone(&scope);
        let hub_r = Rc::clone(&ctx.hub);
        refresh_btn.connect_clicked(move |_| {
            hub_r.send(GuiCommand::FetchServices(sc_r.get()));
        });

        page
    }
}

fn render_units(
    list: &gtk4::ListBox,
    status_pill: &gtk4::Label,
    units: &[ServiceUnit],
    filter: ServiceFilter,
    query: &str,
    ctx: &PageContext,
) {
    clear_listbox(list);
    let shown = filter_service_units(units, filter, query, 120);
    status_pill.set_text(&format!("{} / {}", shown.len(), units.len()));
    for u in shown {
        let row = adw::ActionRow::new();
        row.set_title(&esc(&u.name));
        let mut sub_parts = vec![u.description.clone()];
        if let Some(mem) = u.memory_bytes {
            sub_parts.push(fmt_bytes(mem));
        }
        if let Some(tasks) = u.tasks_current {
            sub_parts.push(format!("{tasks} tasks"));
        }
        sub_parts.push(u.enabled_text().to_string());
        row.set_subtitle(&esc(&sub_parts.join(" · ")));

        let state_p = pill_label(&u.state_text(), u.state_tone());
        row.add_suffix(&state_p);

        let toggle_action = if u.active_state == "active" {
            ServiceAction::Stop
        } else {
            ServiceAction::Start
        };
        let btn_lbl = if toggle_action == ServiceAction::Stop {
            "Stop"
        } else {
            "Start"
        };
        let btn = action_button(btn_lbl, "", None);
        if let Some(reason) = refusal_reason(u, toggle_action) {
            btn.set_sensitive(false);
            btn.set_tooltip_text(Some(&reason));
        }
        let u_clone = u.clone();
        let ctx_c = ctx.clone();
        btn.connect_clicked(move |_| {
            let need_confirm =
                u_clone.scope == ServiceScope::System || toggle_action == ServiceAction::Stop;
            let unit_send = u_clone.clone();
            let hub = Rc::clone(&ctx_c.hub);
            if need_confirm {
                confirm_dialog(
                    &ctx_c.window,
                    &format!("{} {}?", toggle_action.as_str(), unit_send.name),
                    &format!(
                        "Run `systemctl {} {}` on {}?",
                        if unit_send.scope == ServiceScope::User {
                            "--user"
                        } else {
                            "system"
                        },
                        toggle_action.as_str(),
                        unit_send.name
                    ),
                    btn_lbl,
                    toggle_action == ServiceAction::Stop,
                    move || {
                        hub.send(GuiCommand::ServiceAction {
                            scope: unit_send.scope,
                            unit: unit_send.clone(),
                            action: toggle_action,
                        });
                    },
                );
            } else {
                hub.send(GuiCommand::ServiceAction {
                    scope: unit_send.scope,
                    unit: unit_send,
                    action: toggle_action,
                });
            }
        });
        row.add_suffix(&btn);

        let u_det = u.clone();
        let hub_det = Rc::clone(&ctx.hub);
        row.set_activatable(true);
        row.connect_activated(move |_| {
            hub_det.send(GuiCommand::FetchServiceDetails(u_det.clone()));
        });
        list.append(&row);
    }
}

impl PageWidget for ServicesPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ctx
            .hub
            .send(GuiCommand::FetchServices(self.scope.get()));
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::ServicesLoaded { scope, units } => match units {
                Ok(list_u) => {
                    if *scope == ServiceScope::User {
                        *self.units_user.borrow_mut() = list_u.clone();
                    } else {
                        *self.units_system.borrow_mut() = list_u.clone();
                    }
                    if *scope == self.scope.get() {
                        render_units(
                            &self.list,
                            &self.status_pill,
                            list_u,
                            self.filter.get(),
                            &self.query.borrow(),
                            &self.ctx,
                        );
                    }
                }
                Err(e) => {
                    self.status_pill.set_text("Error");
                    (self.ctx.toast)(e);
                }
            },
            GuiEvent::ServiceDetailsLoaded { name, details } => {
                let dlg = adw::Dialog::builder()
                    .title(name)
                    .content_width(420)
                    .content_height(260)
                    .build();
                let grp = adw::PreferencesGroup::new();
                grp.set_margin_top(16);
                grp.set_margin_bottom(16);
                grp.set_margin_start(16);
                grp.set_margin_end(16);
                grp.set_title("Unit Details");
                for (k, v) in [
                    (
                        "Fragment Path",
                        details.fragment.as_deref().unwrap_or("–").to_string(),
                    ),
                    (
                        "Main PID",
                        details
                            .main_pid
                            .map(|p| p.to_string())
                            .unwrap_or_else(|| "–".into()),
                    ),
                    (
                        "Triggered By",
                        if details.triggered_by.is_empty() {
                            "–".into()
                        } else {
                            details.triggered_by.join(", ")
                        },
                    ),
                ] {
                    let r = adw::ActionRow::new();
                    r.set_title(&esc(k));
                    r.set_subtitle(&esc(&v));
                    r.set_subtitle_lines(0);
                    grp.add(&r);
                }
                dlg.set_child(Some(&grp));
                dlg.present(Some(&self.ctx.window));
            }
            _ => {}
        }
    }
}
