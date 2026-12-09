// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Group A Updates & Maintenance page: preflight repo probes, per-item/per-repo selection,
//! one-click Changelog & CVE inspection, snapd/APT/Flatpak/fwupd apply, diffs & history.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use asusius_core::models::{extract_security_advisories, UpdateItem};
use asusius_sys::updates_runner::{item_is_waiting, item_repo, ApplySelection, UpdatesReport};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::pages::{
    action_button, clear_pref_group_rows, esc, pill_label, prefs_scroll_page, set_pill_tone,
    PageContext,
};
use crate::runtime::{GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::viewmodels::fmt_bytes;

pub fn toggle_item_selection(excluded: &mut BTreeSet<String>, id: &str, selected: bool) {
    if selected {
        excluded.remove(id);
    } else {
        excluded.insert(id.to_string());
    }
}

pub fn toggle_repo_selection(excluded_repos: &mut BTreeSet<String>, repo: &str, selected: bool) {
    if selected {
        excluded_repos.remove(repo);
    } else {
        excluded_repos.insert(repo.to_string());
    }
}

pub fn count_selected_and_security(
    report: &UpdatesReport,
    sel: &ApplySelection,
) -> (usize, usize, usize) {
    let selected_items = asusius_sys::updates_runner::filter_selected_items(report, sel);
    let sec = selected_items.iter().filter(|i| i.security).count();
    let waiting = report
        .items()
        .into_iter()
        .filter(|i| item_is_waiting(i))
        .count();
    (selected_items.len(), sec, waiting)
}

pub struct UpdatesPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    summary_row: adw::ActionRow,
    summary_pill: gtk4::Label,
    apply_btn: gtk4::Button,
    progress_row: adw::ActionRow,
    progress_bar: gtk4::ProgressBar,
    preflight_grp: adw::PreferencesGroup,
    preflight_rows: Vec<gtk4::Widget>,
    items_grp: adw::PreferencesGroup,
    item_rows: Vec<gtk4::Widget>,
    diffs_grp: adw::PreferencesGroup,
    diff_rows: Vec<gtk4::Widget>,
    history_grp: adw::PreferencesGroup,
    history_rows: Vec<gtk4::Widget>,
    report: Rc<RefCell<Option<UpdatesReport>>>,
    selection: Rc<RefCell<ApplySelection>>,
}

impl UpdatesPage {
    pub fn new(ctx: PageContext) -> Self {
        let report: Rc<RefCell<Option<UpdatesReport>>> = Rc::new(RefCell::new(None));
        let selection = Rc::new(RefCell::new(ApplySelection {
            skip_unreachable_repos: true,
            ..ApplySelection::default()
        }));

        let g_top = adw::PreferencesGroup::new();
        g_top.set_title(&esc("Software & Firmware Updates"));
        g_top.set_description(Some(
            "Supports APT, Snap (180s interactive timeout), Flatpak, and fwupd firmware.",
        ));

        let check_btn = action_button("Check Now", "", Some("view-refresh-symbolic"));
        let probe_btn = action_button("Probe Repos", "", Some("network-transmit-receive-symbolic"));
        let apply_btn = action_button("Apply Selected", "suggested-action", None);
        apply_btn.set_sensitive(false);

        let hdr_box = gtk4::FlowBox::new();
        hdr_box.set_selection_mode(gtk4::SelectionMode::None);
        hdr_box.set_min_children_per_line(1);
        hdr_box.set_max_children_per_line(3);
        hdr_box.set_column_spacing(6);
        hdr_box.set_row_spacing(6);
        hdr_box.set_margin_bottom(8);
        hdr_box.insert(&probe_btn, -1);
        hdr_box.insert(&check_btn, -1);
        hdr_box.insert(&apply_btn, -1);
        g_top.add(&hdr_box);

        let summary_row = adw::ActionRow::new();
        summary_row.set_title("Update Status");
        summary_row.set_subtitle("Click Check Now to scan all package sources.");
        let summary_pill = pill_label("Idle", "dim");
        summary_row.add_suffix(&summary_pill);
        g_top.add(&summary_row);

        let progress_row = adw::ActionRow::new();
        progress_row.set_title("Applying updates…");
        let progress_bar = gtk4::ProgressBar::new();
        progress_bar.set_valign(gtk4::Align::Center);
        progress_bar.set_size_request(110, -1);
        progress_row.add_suffix(&progress_bar);
        progress_row.set_visible(false);
        g_top.add(&progress_row);

        let preflight_grp = adw::PreferencesGroup::new();
        preflight_grp.set_title(&esc("APT Mirror Preflight & Per-Repo Filters"));

        let items_grp = adw::PreferencesGroup::new();
        items_grp.set_title("Available Packages");

        let diffs_grp = adw::PreferencesGroup::new();
        diffs_grp.set_title("Last Apply Version Diffs");

        let history_grp = adw::PreferencesGroup::new();
        history_grp.set_title("Update History");

        let hub_c = Rc::clone(&ctx.hub);
        check_btn.connect_clicked(move |_| hub_c.send(GuiCommand::CheckUpdates));

        let hub_p = Rc::clone(&ctx.hub);
        probe_btn.connect_clicked(move |_| hub_p.send(GuiCommand::ProbeAptRepos));

        let rep_a = Rc::clone(&report);
        let sel_a = Rc::clone(&selection);
        let hub_a = Rc::clone(&ctx.hub);
        apply_btn.connect_clicked(glib::clone!(
            #[weak]
            progress_row,
            move |_| {
                if let Some(ref r) = *rep_a.borrow() {
                    progress_row.set_visible(true);
                    hub_a.send(GuiCommand::ApplyUpdates {
                        report: r.clone(),
                        selection: sel_a.borrow().clone(),
                    });
                }
            }
        ));

        Self {
            root: prefs_scroll_page(&[
                &g_top,
                &preflight_grp,
                &items_grp,
                &diffs_grp,
                &history_grp,
            ]),
            ctx,
            summary_row,
            summary_pill,
            apply_btn,
            progress_row,
            progress_bar,
            preflight_grp,
            preflight_rows: Vec::new(),
            items_grp,
            item_rows: Vec::new(),
            diffs_grp,
            diff_rows: Vec::new(),
            history_grp,
            history_rows: Vec::new(),
            report,
            selection,
        }
    }
}

impl PageWidget for UpdatesPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ctx.hub.send(GuiCommand::FetchUpdateHistory);
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        match ev {
            GuiEvent::PreflightDone(probes) => {
                clear_pref_group_rows(&self.preflight_grp, &mut self.preflight_rows);
                for pr in probes {
                    let r = adw::ActionRow::new();
                    r.set_title(&esc(&pr.host));
                    r.set_subtitle(&esc(&format!("{} ({} ms)", pr.origin_url, pr.latency_ms)));
                    let tone = if pr.reachable { "ok" } else { "err" };
                    let msg = if pr.reachable {
                        "Reachable"
                    } else {
                        pr.error.as_deref().unwrap_or("Unreachable")
                    };
                    r.add_suffix(&pill_label(msg, tone));
                    let w: gtk4::Widget = r.upcast();
                    self.preflight_grp.add(&w);
                    self.preflight_rows.push(w);
                }
            }
            GuiEvent::UpdatesChecked(res) => match res {
                Ok(rep) => {
                    *self.report.borrow_mut() = Some(rep.clone());
                    let sel_snapshot = self.selection.borrow().clone();
                    let (sel_n, sec_n, wait_n) = count_selected_and_security(rep, &sel_snapshot);
                    self.summary_row.set_subtitle(&format!(
                        "{} update(s) ready · {sec_n} security · {wait_n} held/phased{}",
                        sel_n,
                        if rep.reboot_required {
                            " · Reboot required"
                        } else {
                            ""
                        }
                    ));
                    set_pill_tone(
                        &self.summary_pill,
                        &format!("{sel_n} selected"),
                        if sel_n > 0 { "ok" } else { "dim" },
                    );
                    self.apply_btn.set_sensitive(sel_n > 0);

                    // Populate repo selection checkboxes
                    clear_pref_group_rows(&self.preflight_grp, &mut self.preflight_rows);
                    let mut repo_counts: BTreeMap<String, usize> = BTreeMap::new();
                    for item in rep.items() {
                        if let Some(repo) = item_repo(item) {
                            *repo_counts.entry(repo.to_string()).or_default() += 1;
                        }
                    }
                    for (repo_name, cnt) in repo_counts {
                        let r = adw::ActionRow::new();
                        r.set_title(&esc(&repo_name));
                        r.set_subtitle(&esc(&format!("{cnt} package(s) from this origin")));
                        let cb = gtk4::CheckButton::new();
                        cb.set_active(!sel_snapshot.excluded_repos.contains(&repo_name));
                        cb.set_valign(gtk4::Align::Center);
                        let sel_r = Rc::clone(&self.selection);
                        let repo_c = repo_name.clone();
                        cb.connect_toggled(move |b| {
                            toggle_repo_selection(
                                &mut sel_r.borrow_mut().excluded_repos,
                                &repo_c,
                                b.is_active(),
                            );
                        });
                        r.add_prefix(&cb);
                        let w: gtk4::Widget = r.upcast();
                        self.preflight_grp.add(&w);
                        self.preflight_rows.push(w);
                    }

                    // Populate individual package rows + Changelog/CVE inspect button
                    clear_pref_group_rows(&self.items_grp, &mut self.item_rows);
                    for item in rep.items().into_iter().take(120) {
                        let r = adw::ActionRow::new();
                        r.set_title(&esc(&format!("{} [{}]", item.name, item.source)));
                        let sz = item.size.map(fmt_bytes).unwrap_or_else(|| "–".into());
                        let ver = format!(
                            "{} -> {} · {sz}",
                            item.current.as_deref().unwrap_or("new"),
                            item.available.as_deref().unwrap_or("latest"),
                        );
                        r.set_subtitle(&esc(&ver));

                        let cb = gtk4::CheckButton::new();
                        cb.set_active(!sel_snapshot.excluded_ids.contains(&item.id));
                        cb.set_sensitive(!item_is_waiting(item));
                        cb.set_valign(gtk4::Align::Center);
                        let sel_i = Rc::clone(&self.selection);
                        let id_c = item.id.clone();
                        cb.connect_toggled(move |b| {
                            toggle_item_selection(
                                &mut sel_i.borrow_mut().excluded_ids,
                                &id_c,
                                b.is_active(),
                            );
                        });
                        r.add_prefix(&cb);

                        if item.security {
                            r.add_suffix(&pill_label("Security", "err"));
                        }
                        if item_is_waiting(item) {
                            r.add_suffix(&pill_label("Held", "warn"));
                        }

                        let ch_btn = action_button("Changelog & CVEs", "", None);
                        let item_c: UpdateItem = item.clone();
                        let hub_ch = Rc::clone(&self.ctx.hub);
                        ch_btn.connect_clicked(move |_| {
                            hub_ch.send(GuiCommand::FetchChangelog(item_c.clone()));
                        });
                        r.add_suffix(&ch_btn);

                        let w: gtk4::Widget = r.upcast();
                        self.items_grp.add(&w);
                        self.item_rows.push(w);
                    }
                }
                Err(e) => {
                    set_pill_tone(&self.summary_pill, "Error", "err");
                    self.summary_row.set_subtitle(&esc(e));
                }
            },
            GuiEvent::ChangelogLoaded(res) => match res {
                Ok(entry) => {
                    let advs = if entry.advisories.is_empty() {
                        extract_security_advisories(&entry.summary)
                    } else {
                        entry.advisories.clone()
                    };
                    let dlg = adw::Dialog::builder()
                        .title(format!("Changelog: {}", entry.package))
                        .content_width(520)
                        .content_height(420)
                        .build();
                    let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
                    vbox.set_margin_top(14);
                    vbox.set_margin_bottom(14);
                    vbox.set_margin_start(14);
                    vbox.set_margin_end(14);

                    if !advs.is_empty() {
                        let flow = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                        for a in &advs {
                            flow.append(&pill_label(&a.id, "err"));
                        }
                        vbox.append(&flow);
                    }
                    let txt = gtk4::TextView::new();
                    txt.set_editable(false);
                    txt.set_wrap_mode(gtk4::WrapMode::WordChar);
                    txt.buffer().set_text(&entry.summary);
                    let sc = gtk4::ScrolledWindow::new();
                    sc.set_vexpand(true);
                    sc.set_child(Some(&txt));
                    vbox.append(&sc);
                    dlg.set_child(Some(&vbox));
                    dlg.present(Some(&self.ctx.window));
                }
                Err(e) => (self.ctx.toast)(e),
            },
            GuiEvent::UpdateProgress(p) => {
                self.progress_row.set_visible(true);
                self.progress_row.set_subtitle(&esc(&p.line));
                self.progress_bar.set_fraction(p.fraction.clamp(0.0, 1.0));
            }
            GuiEvent::UpdatesApplied { diffs, ok, summary } => {
                self.progress_row.set_visible(false);
                set_pill_tone(
                    &self.summary_pill,
                    if *ok { "Complete" } else { "Failed" },
                    if *ok { "ok" } else { "err" },
                );
                self.summary_row.set_subtitle(&esc(summary));
                clear_pref_group_rows(&self.diffs_grp, &mut self.diff_rows);
                for d in diffs.iter().take(40) {
                    let r = adw::ActionRow::new();
                    r.set_title(&esc(&d.name));
                    r.set_subtitle(&esc(&format!(
                        "{} -> {}",
                        d.before.as_deref().unwrap_or("none"),
                        d.after.as_deref().unwrap_or("removed")
                    )));
                    let w: gtk4::Widget = r.upcast();
                    self.diffs_grp.add(&w);
                    self.diff_rows.push(w);
                }
            }
            GuiEvent::UpdateHistoryLoaded(recs) => {
                clear_pref_group_rows(&self.history_grp, &mut self.history_rows);
                for rec in recs.iter().rev().take(15) {
                    let r = adw::ActionRow::new();
                    r.set_title(&format!("{} ({} item(s))", rec.trigger, rec.items.len()));
                    r.set_subtitle(&format!("{} version diff(s)", rec.diffs.len()));
                    if rec.reboot_required {
                        r.add_suffix(&pill_label("Reboot", "warn"));
                    }
                    let w: gtk4::Widget = r.upcast();
                    self.history_grp.add(&w);
                    self.history_rows.push(w);
                }
            }
            _ => {}
        }
    }
}
