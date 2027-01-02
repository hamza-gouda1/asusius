// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Opt-in live click-to-highlight UI review & comment mode (`--review` or `ASUSIUS_REVIEW=1`).
//! Zero widgets, handlers, or overhead are created when disabled.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use serde::{Deserialize, Serialize};

use crate::theme::{is_dark, new_layout, sans_font_desc};

#[derive(Debug, Clone, Default)]
pub struct ReviewLaunchConfig {
    pub enabled: bool,
    pub file: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewCategory {
    Fix,
    Design,
    Copy,
    Bug,
}

impl ReviewCategory {
    pub const ALL: [Self; 4] = [Self::Fix, Self::Design, Self::Copy, Self::Bug];

    pub fn label(self) -> &'static str {
        match self {
            Self::Fix => "Fix",
            Self::Design => "Design",
            Self::Copy => "Copy",
            Self::Bug => "Bug",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewNote {
    pub id: usize,
    pub page_key: String,
    pub page_title: String,
    pub source_hint: String,
    pub widget_type: String,
    pub widget_name: String,
    pub css_classes: Vec<String>,
    pub text_snippet: String,
    pub widget_path: String,
    pub bounds: [i32; 4],
    pub window_size: [i32; 2],
    pub color_scheme: String,
    pub category: ReviewCategory,
    pub comment: String,
    #[serde(default)]
    pub done: bool,
}

pub fn default_review_file_path() -> PathBuf {
    if Path::new("Cargo.toml").is_file() && Path::new("crates/asusius-gui").is_dir() {
        PathBuf::from("build/review-notes.md")
    } else {
        asusius_core::config::state_dir().join("review-notes.md")
    }
}

const MAX_REVIEW_JSON_BYTES: u64 = 4 * 1024 * 1024;
static REVIEW_TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

pub fn sidecar_json_path(md_path: &Path) -> PathBuf {
    let mut out = md_path.to_path_buf();
    out.set_extension("json");
    if out == md_path {
        let mut s = md_path.as_os_str().to_os_string();
        s.push(".notes.json");
        PathBuf::from(s)
    } else {
        out
    }
}

fn write_file_atomic_no_symlink(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("refusing to overwrite symlink {}", path.display()),
            ));
        }
    }
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("review");
    let pid = std::process::id();
    let seq = REVIEW_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(".{name}.{pid}.{seq}.tmp"));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

pub fn page_source_hint(page_key: &str, widget_path: &str) -> &'static str {
    let path_low = widget_path.to_ascii_lowercase();
    if path_low.contains("navigation-sidebar")
        || path_low.contains("sidebar-brand")
        || path_low.contains("headerbar")
    {
        return "crates/asusius-gui/src/shell.rs";
    }
    match page_key {
        "dashboard" => "crates/asusius-gui/src/pages/dashboard.rs",
        "processes" => "crates/asusius-gui/src/pages/processes.rs",
        "services" => "crates/asusius-gui/src/pages/services.rs",
        "cpu" => "crates/asusius-gui/src/pages/cpu.rs",
        "memory" => "crates/asusius-gui/src/pages/memory.rs",
        "dgpu" => "crates/asusius-gui/src/pages/dgpu.rs",
        "igpu" => "crates/asusius-gui/src/pages/igpu.rs",
        "fanmon" => "crates/asusius-gui/src/pages/fanmon.rs",
        "storage" => "crates/asusius-gui/src/pages/storage.rs",
        "network" => "crates/asusius-gui/src/pages/network.rs",
        "performance" => "crates/asusius-gui/src/pages/performance.rs",
        "fans" => "crates/asusius-gui/src/pages/fans.rs",
        "gpu" => "crates/asusius-gui/src/pages/gpu.rs",
        "display" => "crates/asusius-gui/src/pages/display.rs",
        "gestures" => "crates/asusius-gui/src/pages/gestures.rs",
        "battery" => "crates/asusius-gui/src/pages/battery.rs",
        "keyboard" => "crates/asusius-gui/src/pages/keyboard.rs",
        "automation" => "crates/asusius-gui/src/pages/automation.rs",
        "agent" => "crates/asusius-gui/src/pages/agent.rs",
        "updates" => "crates/asusius-gui/src/pages/updates.rs",
        "about" => "crates/asusius-gui/src/pages/about.rs",
        _ => "crates/asusius-gui/src/shell.rs",
    }
}

fn append_markdown_note(out: &mut String, n: &ReviewNote, resolved: bool) {
    let [x, y, w, h] = n.bounds;
    let [ww, wh] = n.window_size;
    let classes = if n.css_classes.is_empty() {
        String::new()
    } else {
        format!(".{}", n.css_classes.join("."))
    };
    let snippet = if n.text_snippet.trim().is_empty() {
        "(no visible text)".to_string()
    } else {
        format!("\"{}\"", n.text_snippet.replace('\n', " "))
    };
    if resolved {
        out.push_str(&format!(
            "### #{} [Done · {}] {} (`{}`)\n",
            n.id,
            n.category.label(),
            n.page_title,
            n.source_hint
        ));
    } else {
        out.push_str(&format!(
            "## #{} [{}] {} (`{}`)\n",
            n.id,
            n.category.label(),
            n.page_title,
            n.source_hint
        ));
    }
    out.push_str(&format!("- **Element:** `{}{}`", n.widget_type, classes));
    if !n.widget_name.is_empty() && n.widget_name != n.widget_type {
        out.push_str(&format!(" (`#{}`)", n.widget_name));
    }
    out.push('\n');
    out.push_str(&format!("- **Text:** {snippet}\n"));
    out.push_str(&format!("- **Path:** `{}`\n", n.widget_path));
    out.push_str(&format!(
        "- **Bounds:** `({x}, {y}, {w}×{h})` in `{ww}×{wh}` ({})\n",
        n.color_scheme
    ));
    out.push_str(&format!(
        "- **Comment:** {}\n\n",
        n.comment.trim().replace('\n', "\n  ")
    ));
}

pub fn format_review_markdown_filtered(notes: &[ReviewNote], include_done: bool) -> String {
    let mut out = String::from("# Asusius Live UI Review Notes\n\n");
    if notes.is_empty() {
        out.push_str("_No review notes recorded yet._\n");
        return out;
    }
    let open: Vec<&ReviewNote> = notes.iter().filter(|n| !n.done).collect();
    let done: Vec<&ReviewNote> = notes.iter().filter(|n| n.done).collect();

    if open.is_empty() && (!include_done || done.is_empty()) {
        out.push_str("_No open review notes._\n");
        return out;
    }
    for n in open {
        append_markdown_note(&mut out, n, false);
    }
    if include_done && !done.is_empty() {
        out.push_str("## Resolved (Done)\n\n");
        for n in done {
            append_markdown_note(&mut out, n, true);
        }
    }
    out
}

pub fn format_review_markdown(notes: &[ReviewNote]) -> String {
    format_review_markdown_filtered(notes, true)
}

pub fn set_note_done(notes: &mut [ReviewNote], id: usize, done: bool) -> bool {
    if let Some(note) = notes.iter_mut().find(|n| n.id == id) {
        note.done = done;
        true
    } else {
        false
    }
}

pub fn open_notes_count(notes: &[ReviewNote]) -> usize {
    notes.iter().filter(|n| !n.done).count()
}

pub fn load_review_notes(md_path: &Path) -> Vec<ReviewNote> {
    let json_path = sidecar_json_path(md_path);
    let Ok(meta) = fs::symlink_metadata(&json_path) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() || meta.len() > MAX_REVIEW_JSON_BYTES {
        return Vec::new();
    }
    let Ok(raw) = fs::read_to_string(json_path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn step_chain_index(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let max_idx = len.saturating_sub(1);
    let next = (current.min(max_idx) as isize).saturating_add(delta);
    next.clamp(0, max_idx as isize) as usize
}

pub fn update_note_in_place(
    notes: &mut [ReviewNote],
    id: usize,
    category: ReviewCategory,
    comment: String,
) -> bool {
    if let Some(note) = notes.iter_mut().find(|n| n.id == id) {
        note.category = category;
        note.comment = comment;
        true
    } else {
        false
    }
}

pub fn save_review_notes(md_path: &Path, notes: &[ReviewNote]) -> std::io::Result<()> {
    if let Some(parent) = md_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let json_path = sidecar_json_path(md_path);
    let md = format_review_markdown(notes);
    let json = serde_json::to_string_pretty(notes).map_err(std::io::Error::other)?;
    write_file_atomic_no_symlink(md_path, md.as_bytes())?;
    write_file_atomic_no_symlink(&json_path, json.as_bytes())?;
    Ok(())
}

fn collapse_truncate(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (i, ch) in collapsed.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn extract_widget_text(w: &gtk4::Widget, max_depth: usize) -> String {
    if let Some(lbl) = w.downcast_ref::<gtk4::Label>() {
        let t = lbl.text();
        if !t.trim().is_empty() {
            return collapse_truncate(&t, 80);
        }
    }
    if let Some(btn) = w.downcast_ref::<gtk4::Button>() {
        if let Some(t) = btn.label() {
            if !t.trim().is_empty() {
                return collapse_truncate(&t, 80);
            }
        }
    }
    if let Some(row) = w.downcast_ref::<adw::ActionRow>() {
        let title = row.title();
        let sub = row.subtitle().unwrap_or_default();
        let combined = if sub.trim().is_empty() {
            title.to_string()
        } else {
            format!("{title} — {sub}")
        };
        if !combined.trim().is_empty() {
            return collapse_truncate(&combined, 80);
        }
    }
    if let Some(grp) = w.downcast_ref::<adw::PreferencesGroup>() {
        let t = grp.title();
        if !t.trim().is_empty() {
            return collapse_truncate(&t, 80);
        }
    }
    if max_depth == 0 {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut cur = w.first_child();
    while let Some(child) = cur {
        if child.is_visible() {
            let txt = extract_widget_text(&child, max_depth - 1);
            if !txt.is_empty() && !parts.contains(&txt) {
                parts.push(txt);
                if parts.len() >= 2 {
                    break;
                }
            }
        }
        cur = child.next_sibling();
    }
    collapse_truncate(&parts.join(" · "), 80)
}

fn widget_descriptor(w: &gtk4::Widget) -> String {
    let ty = w.type_().name();
    let classes: Vec<String> = w
        .css_classes()
        .into_iter()
        .map(|s| s.to_string())
        .filter(|c| !c.is_empty())
        .take(3)
        .collect();
    if classes.is_empty() {
        ty.to_string()
    } else {
        format!("{ty}.{}", classes.join("."))
    }
}

fn build_widget_path(w: &gtk4::Widget, stop_at: &gtk4::Widget) -> String {
    let mut chain = Vec::new();
    let mut cur = Some(w.clone());
    while let Some(node) = cur {
        if &node == stop_at {
            break;
        }
        chain.push(widget_descriptor(&node));
        if chain.len() >= 6 {
            break;
        }
        cur = node.parent();
    }
    chain.reverse();
    chain.join(" > ")
}

fn point_in_widget(w: &gtk4::Widget, rel_to: &gtk4::Widget, x: f64, y: f64) -> bool {
    if let Some(b) = w.compute_bounds(rel_to) {
        let bx = f64::from(b.x());
        let by = f64::from(b.y());
        let bw = f64::from(b.width());
        let bh = f64::from(b.height());
        x >= bx && x <= bx + bw && y >= by && y <= by + bh
    } else {
        false
    }
}

#[derive(Clone)]
struct PickedTarget {
    widget_type: String,
    widget_name: String,
    css_classes: Vec<String>,
    text_snippet: String,
    widget_path: String,
    source_hint: String,
    bounds: [i32; 4],
}

fn pick_target_widget(
    pick_root: &gtk4::Widget,
    x: f64,
    y: f64,
    depth: usize,
) -> Option<gtk4::Widget> {
    let mut target = pick_root.pick(x, y, gtk4::PickFlags::DEFAULT)?;
    if &target == pick_root {
        return None;
    }
    for _ in 0..depth {
        let Some(parent) = target.parent() else {
            break;
        };
        if &parent == pick_root {
            break;
        }
        target = parent;
    }
    Some(target)
}

const MAX_CHAIN_DEPTH: usize = 8;

fn collect_target_chain(
    pick_root: &gtk4::Widget,
    overlay: &gtk4::Widget,
    x: f64,
    y: f64,
    page_key: &str,
) -> Vec<PickedTarget> {
    let mut chain = Vec::new();
    let Some(mut cur) = pick_root.pick(x, y, gtk4::PickFlags::DEFAULT) else {
        return chain;
    };
    if &cur == pick_root {
        return chain;
    }
    for _ in 0..=MAX_CHAIN_DEPTH {
        if let Some(snap) = snapshot_target(&cur, overlay, page_key) {
            chain.push(snap);
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        if &parent == pick_root {
            break;
        }
        cur = parent;
    }
    chain
}

fn snapshot_target(
    w: &gtk4::Widget,
    overlay: &gtk4::Widget,
    page_key: &str,
) -> Option<PickedTarget> {
    let b = w.compute_bounds(overlay)?;
    let css_classes: Vec<String> = w
        .css_classes()
        .into_iter()
        .map(|s| s.to_string())
        .filter(|c| !c.is_empty())
        .collect();
    let widget_path = build_widget_path(w, overlay);
    let source_hint = page_source_hint(page_key, &widget_path).to_string();
    Some(PickedTarget {
        widget_type: w.type_().name().to_string(),
        widget_name: w.widget_name().to_string(),
        css_classes,
        text_snippet: extract_widget_text(w, 5),
        widget_path,
        source_hint,
        bounds: [
            b.x().round() as i32,
            b.y().round() as i32,
            b.width().round().max(1.0) as i32,
            b.height().round().max(1.0) as i32,
        ],
    })
}

struct ReviewState {
    pick_mode: Cell<bool>,
    ancestor_depth: Cell<usize>,
    last_xy: Cell<Option<(f64, f64)>>,
    hovered: RefCell<Option<PickedTarget>>,
    pending_target: RefCell<Option<PickedTarget>>,
    pending_chain: RefCell<Vec<PickedTarget>>,
    pending_chain_idx: Cell<usize>,
    pending_page: RefCell<(String, String)>,
    editing_note_id: Cell<Option<usize>>,
    selected_cat: Cell<ReviewCategory>,
    show_done: Cell<bool>,
    notes: RefCell<Vec<ReviewNote>>,
    next_id: Cell<usize>,
    review_file: PathBuf,
}

pub fn attach_review_overlay(
    win: &adw::ApplicationWindow,
    toast_overlay: &adw::ToastOverlay,
    stack: &gtk4::Stack,
    get_active_page: Rc<dyn Fn() -> (String, String)>,
    navigate_to: Rc<dyn Fn(&str)>,
    review_file: PathBuf,
) {
    let loaded = load_review_notes(&review_file);
    let next_id = loaded.iter().map(|n| n.id).max().unwrap_or(0) + 1;
    let state = Rc::new(ReviewState {
        pick_mode: Cell::new(false),
        ancestor_depth: Cell::new(0),
        last_xy: Cell::new(None),
        hovered: RefCell::new(None),
        pending_target: RefCell::new(None),
        pending_chain: RefCell::new(Vec::new()),
        pending_chain_idx: Cell::new(0),
        pending_page: RefCell::new((String::new(), String::new())),
        editing_note_id: Cell::new(None),
        selected_cat: Cell::new(ReviewCategory::Fix),
        show_done: Cell::new(false),
        notes: RefCell::new(loaded),
        next_id: Cell::new(next_id),
        review_file,
    });

    let overlay = gtk4::Overlay::new();
    win.set_content(None::<&gtk4::Widget>);
    overlay.set_child(Some(toast_overlay));
    win.set_content(Some(&overlay));

    // Transparent non-interactive drawing layer for highlight box & numbered pins
    let canvas = gtk4::DrawingArea::new();
    canvas.set_can_target(false);
    canvas.set_focusable(false);
    canvas.set_hexpand(true);
    canvas.set_vexpand(true);
    {
        let st_d = Rc::clone(&state);
        let get_page_d = Rc::clone(&get_active_page);
        canvas.set_draw_func(move |_area, cr, width, height| {
            let dark = is_dark();
            let (page_key, _) = get_page_d();

            // Draw numbered pins for notes on the active page (done notes hidden unless toggled)
            let show_done = st_d.show_done.get();
            let notes = st_d.notes.borrow();
            for note in notes
                .iter()
                .filter(|n| n.page_key == page_key && (show_done || !n.done))
            {
                let [x, y, _, _] = note.bounds;
                let px = f64::from(x).clamp(12.0, (width - 14).max(12) as f64);
                let py = f64::from(y).clamp(12.0, (height - 14).max(12) as f64);
                let alpha = if note.done { 0.42 } else { 0.96 };
                cr.arc(px, py, 10.5, 0.0, std::f64::consts::TAU);
                if dark {
                    cr.set_source_rgba(0.824, 0.722, 0.557, alpha);
                } else {
                    cr.set_source_rgba(0.478, 0.122, 0.169, alpha);
                }
                let _ = cr.fill();

                let layout = new_layout(cr);
                layout.set_font_description(Some(&sans_font_desc(8.0, true)));
                layout.set_text(&note.id.to_string());
                let (tw, th) = layout.pixel_size();
                if dark {
                    cr.set_source_rgba(0.10, 0.08, 0.075, if note.done { 0.72 } else { 1.0 });
                } else {
                    cr.set_source_rgba(0.98, 0.96, 0.94, if note.done { 0.72 } else { 1.0 });
                }
                cr.move_to(px - f64::from(tw) / 2.0, py - f64::from(th) / 2.0);
                pangocairo::functions::show_layout(cr, &layout);
            }
            drop(notes);

            // Draw hovered widget highlight when Highlight mode is active
            if !st_d.pick_mode.get() {
                return;
            }
            let Some(ref target) = *st_d.hovered.borrow() else {
                return;
            };
            let [x, y, w, h] = target.bounds;
            let (fx, fy, fw, fh) = (f64::from(x), f64::from(y), f64::from(w), f64::from(h));
            if dark {
                cr.set_source_rgba(0.824, 0.722, 0.557, 0.14);
            } else {
                cr.set_source_rgba(0.478, 0.122, 0.169, 0.11);
            }
            cr.rectangle(fx, fy, fw, fh);
            let _ = cr.fill();

            if dark {
                cr.set_source_rgba(0.824, 0.722, 0.557, 0.95);
            } else {
                cr.set_source_rgba(0.478, 0.122, 0.169, 0.95);
            }
            cr.set_line_width(2.0);
            cr.rectangle(fx + 1.0, fy + 1.0, (fw - 2.0).max(1.0), (fh - 2.0).max(1.0));
            let _ = cr.stroke();

            // Floating label pill
            let snippet = if target.text_snippet.is_empty() {
                String::new()
            } else {
                format!(" · \"{}\"", collapse_truncate(&target.text_snippet, 32))
            };
            let depth = st_d.ancestor_depth.get();
            let tag = format!("{}{} [d:{depth}]", target.widget_type, snippet);
            let layout = new_layout(cr);
            layout.set_font_description(Some(&sans_font_desc(9.0, false)));
            layout.set_text(&tag);
            let (lw, lh) = layout.pixel_size();
            let pad_x = 8.0;
            let pad_y = 4.0;
            let pw = f64::from(lw) + pad_x * 2.0;
            let ph = f64::from(lh) + pad_y * 2.0;
            let lx = fx.clamp(6.0, (f64::from(width) - pw - 6.0).max(6.0));
            let ly = if fy > ph + 6.0 {
                fy - ph - 4.0
            } else {
                (fy + fh + 4.0).min((f64::from(height) - ph - 6.0).max(6.0))
            };
            if dark {
                cr.set_source_rgba(0.11, 0.086, 0.082, 0.95);
            } else {
                cr.set_source_rgba(0.10, 0.08, 0.075, 0.92);
            }
            cr.rectangle(lx, ly, pw, ph);
            let _ = cr.fill();
            cr.set_source_rgba(0.95, 0.93, 0.89, 1.0);
            cr.move_to(lx + pad_x, ly + pad_y);
            pangocairo::functions::show_layout(cr, &layout);
        });
    }
    overlay.add_overlay(&canvas);

    {
        let canvas_w = canvas.downgrade();
        stack.connect_visible_child_name_notify(move |_| {
            if let Some(c) = canvas_w.upgrade() {
                c.queue_draw();
            }
        });
    }

    // Floating Review Bar (bottom-right)
    let review_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    review_bar.add_css_class("review-bar");
    review_bar.set_halign(gtk4::Align::End);
    review_bar.set_valign(gtk4::Align::End);
    review_bar.set_margin_end(14);
    review_bar.set_margin_bottom(14);

    let pick_btn = gtk4::ToggleButton::with_label("Highlight");
    pick_btn.add_css_class("pill-button");
    pick_btn.set_tooltip_text(Some(
        "Click any element to highlight and comment (Ctrl+Shift+P). Hold Shift/Ctrl + scroll (or [ / ]) to change depth.",
    ));

    let notes_btn = gtk4::MenuButton::new();
    notes_btn.add_css_class("pill-button");
    {
        let init_notes = state.notes.borrow();
        let open = open_notes_count(&init_notes);
        let done = init_notes.len().saturating_sub(open);
        notes_btn.set_label(&format!("Notes ({open})"));
        notes_btn.set_tooltip_text(Some(&format!(
            "View, jump to, mark done, or delete saved review notes ({open} open, {done} done)"
        )));
    }

    let copy_btn = gtk4::Button::with_label("Copy");
    copy_btn.add_css_class("pill-button");
    copy_btn.set_tooltip_text(Some("Copy visible review notes as Markdown to clipboard"));

    review_bar.append(&pick_btn);
    review_bar.append(&notes_btn);
    review_bar.append(&copy_btn);
    overlay.add_overlay(&review_bar);

    let refresh_notes_count = {
        let st_n = Rc::clone(&state);
        let nb_w = notes_btn.downgrade();
        let canvas_w = canvas.downgrade();
        Rc::new(move || {
            let notes = st_n.notes.borrow();
            let open = open_notes_count(&notes);
            let done = notes.len().saturating_sub(open);
            drop(notes);
            if let Some(nb) = nb_w.upgrade() {
                nb.set_label(&format!("Notes ({open})"));
                nb.set_tooltip_text(Some(&format!(
                    "View, jump to, mark done, or delete saved review notes ({open} open, {done} done)"
                )));
            }
            if let Some(c) = canvas_w.upgrade() {
                c.queue_draw();
            }
        })
    };

    // Notes list popover (handlers wired after comment_pop so inline Edit can open it)
    let notes_pop = gtk4::Popover::new();
    let notes_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    notes_box.set_margin_top(10);
    notes_box.set_margin_bottom(10);
    notes_box.set_margin_start(10);
    notes_box.set_margin_end(10);
    notes_box.set_width_request(380);
    notes_pop.set_child(Some(&notes_box));
    notes_btn.set_popover(Some(&notes_pop));

    // Inline comment popover anchored at the clicked widget bounds
    let comment_pop = gtk4::Popover::new();
    comment_pop.set_parent(&overlay);
    comment_pop.set_autohide(true);
    let cp_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    cp_box.set_margin_top(12);
    cp_box.set_margin_bottom(12);
    cp_box.set_margin_start(12);
    cp_box.set_margin_end(12);
    cp_box.set_width_request(340);

    let cp_title = gtk4::Label::new(Some("Review note"));
    cp_title.add_css_class("heading");
    cp_title.set_xalign(0.0);
    let cp_meta = gtk4::Label::new(None);
    cp_meta.add_css_class("dim-label");
    cp_meta.set_wrap(true);
    cp_meta.set_xalign(0.0);

    let step_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    let step_parent_btn = gtk4::Button::with_label("↑ Parent");
    step_parent_btn.add_css_class("flat");
    step_parent_btn.add_css_class("review-step-btn");
    step_parent_btn.set_tooltip_text(Some("Select the enclosing parent widget"));
    let step_child_btn = gtk4::Button::with_label("↓ Child");
    step_child_btn.add_css_class("flat");
    step_child_btn.add_css_class("review-step-btn");
    step_child_btn.set_tooltip_text(Some("Select the narrower child widget"));
    let step_lbl = gtk4::Label::new(None);
    step_lbl.add_css_class("caption");
    step_lbl.add_css_class("dim-label");
    step_lbl.add_css_class("numeric");
    step_lbl.set_hexpand(true);
    step_lbl.set_xalign(1.0);
    step_row.append(&step_parent_btn);
    step_row.append(&step_child_btn);
    step_row.append(&step_lbl);
    step_row.set_visible(false);

    let cat_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    cat_row.add_css_class("linked");
    let mut first_cat: Option<gtk4::ToggleButton> = None;
    let mut cat_btns: Vec<(ReviewCategory, gtk4::ToggleButton)> = Vec::new();
    for cat in ReviewCategory::ALL {
        let tb = gtk4::ToggleButton::with_label(cat.label());
        tb.add_css_class("review-cat-btn");
        tb.set_hexpand(true);
        if let Some(ref g) = first_cat {
            tb.set_group(Some(g));
        } else {
            tb.set_active(true);
            first_cat = Some(tb.clone());
        }
        let st_cat = Rc::clone(&state);
        tb.connect_toggled(move |b| {
            if b.is_active() {
                st_cat.selected_cat.set(cat);
            }
        });
        cat_row.append(&tb);
        cat_btns.push((cat, tb));
    }

    let text_view = gtk4::TextView::new();
    text_view.set_wrap_mode(gtk4::WrapMode::WordChar);
    text_view.set_top_margin(6);
    text_view.set_bottom_margin(6);
    text_view.set_left_margin(8);
    text_view.set_right_margin(8);
    let tv_scroll = gtk4::ScrolledWindow::new();
    tv_scroll.set_min_content_height(76);
    tv_scroll.set_has_frame(true);
    tv_scroll.set_child(Some(&text_view));

    let cp_btns = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let hint_lbl = gtk4::Label::new(Some("Ctrl+Enter saves"));
    hint_lbl.add_css_class("caption");
    hint_lbl.add_css_class("dim-label");
    hint_lbl.set_hexpand(true);
    hint_lbl.set_xalign(0.0);
    let cancel_btn = gtk4::Button::with_label("Cancel");
    let save_btn = gtk4::Button::with_label("Save note");
    save_btn.add_css_class("suggested-action");
    cp_btns.append(&hint_lbl);
    cp_btns.append(&cancel_btn);
    cp_btns.append(&save_btn);

    cp_box.append(&cp_title);
    cp_box.append(&cp_meta);
    cp_box.append(&step_row);
    cp_box.append(&cat_row);
    cp_box.append(&tv_scroll);
    cp_box.append(&cp_btns);
    comment_pop.set_child(Some(&cp_box));

    let apply_chain_selection = {
        let st_ch = Rc::clone(&state);
        let cp_title_w = cp_title.downgrade();
        let cp_meta_w = cp_meta.downgrade();
        let step_row_w = step_row.downgrade();
        let step_parent_w = step_parent_btn.downgrade();
        let step_child_w = step_child_btn.downgrade();
        let step_lbl_w = step_lbl.downgrade();
        let pop_w = comment_pop.downgrade();
        let canvas_w = canvas.downgrade();
        Rc::new(move |idx: usize| {
            let chain = st_ch.pending_chain.borrow();
            let len = chain.len();
            if len == 0 {
                return;
            }
            let clamped = idx.min(len - 1);
            let picked = chain[clamped].clone();
            drop(chain);

            st_ch.pending_chain_idx.set(clamped);
            st_ch.ancestor_depth.set(clamped);
            let (_, page_title) = st_ch.pending_page.borrow().clone();
            if let Some(t) = cp_title_w.upgrade() {
                t.set_text(&format!("{page_title} · {}", picked.widget_type));
            }
            let snip = if picked.text_snippet.is_empty() {
                "(no text)".to_string()
            } else {
                format!("\"{}\"", collapse_truncate(&picked.text_snippet, 48))
            };
            if let Some(m) = cp_meta_w.upgrade() {
                m.set_text(&format!("{snip}\n{}", picked.source_hint));
            }
            if let Some(sr) = step_row_w.upgrade() {
                sr.set_visible(len > 1);
            }
            if let Some(sp) = step_parent_w.upgrade() {
                sp.set_sensitive(clamped + 1 < len);
            }
            if let Some(sc) = step_child_w.upgrade() {
                sc.set_sensitive(clamped > 0);
            }
            if let Some(sl) = step_lbl_w.upgrade() {
                sl.set_text(&format!("Level {} / {}", clamped + 1, len));
            }
            let [bx, by, bw, bh] = picked.bounds;
            *st_ch.pending_target.borrow_mut() = Some(picked.clone());
            *st_ch.hovered.borrow_mut() = Some(picked);
            if let Some(p) = pop_w.upgrade() {
                let rect = gdk::Rectangle::new(bx, by, bw.max(1), bh.max(1));
                p.set_pointing_to(Some(&rect));
            }
            if let Some(c) = canvas_w.upgrade() {
                c.queue_draw();
            }
        })
    };

    {
        let st_p = Rc::clone(&state);
        let apply = Rc::clone(&apply_chain_selection);
        step_parent_btn.connect_clicked(move |_| {
            let len = st_p.pending_chain.borrow().len();
            let next = step_chain_index(st_p.pending_chain_idx.get(), len, 1);
            apply(next);
        });
    }
    {
        let st_p = Rc::clone(&state);
        let apply = Rc::clone(&apply_chain_selection);
        step_child_btn.connect_clicked(move |_| {
            let len = st_p.pending_chain.borrow().len();
            let next = step_chain_index(st_p.pending_chain_idx.get(), len, -1);
            apply(next);
        });
    }

    {
        let st_cl = Rc::clone(&state);
        let save_w = save_btn.downgrade();
        let step_w = step_row.downgrade();
        comment_pop.connect_closed(move |_| {
            st_cl.editing_note_id.set(None);
            st_cl.pending_chain.borrow_mut().clear();
            *st_cl.pending_target.borrow_mut() = None;
            if let Some(sb) = save_w.upgrade() {
                sb.set_label("Save note");
            }
            if let Some(sr) = step_w.upgrade() {
                sr.set_visible(false);
            }
        });
    }

    // Wire Notes list popover with Done/Reopen, Show done toggle, Open, Edit (inline), Delete, and Clear all
    type RebuildSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    let rebuild_slot: RebuildSlot = Rc::new(RefCell::new(None));
    {
        let st_p = Rc::clone(&state);
        let nb_box_w = notes_box.downgrade();
        let nav_c = Rc::clone(&navigate_to);
        let ref_c = Rc::clone(&refresh_notes_count);
        let toast_w = toast_overlay.downgrade();
        let pop_w = notes_pop.downgrade();
        let win_w = win.downgrade();
        let cpop_w = comment_pop.downgrade();
        let cp_title_w = cp_title.downgrade();
        let cp_meta_w = cp_meta.downgrade();
        let step_row_w = step_row.downgrade();
        let save_w = save_btn.downgrade();
        let tv_w = text_view.downgrade();
        let canvas_w = canvas.downgrade();
        let cat_btns_w: Vec<(ReviewCategory, glib::WeakRef<gtk4::ToggleButton>)> =
            cat_btns.iter().map(|(c, b)| (*c, b.downgrade())).collect();
        let slot_c = Rc::clone(&rebuild_slot);
        let rebuild: Rc<dyn Fn()> = Rc::new(move || {
            let Some(nb_box) = nb_box_w.upgrade() else {
                return;
            };
            while let Some(ch) = nb_box.first_child() {
                nb_box.remove(&ch);
            }
            let list = st_p.notes.borrow().clone();
            if list.is_empty() {
                let empty = gtk4::Label::new(Some(
                    "No notes yet. Click Highlight (or Ctrl+Shift+P) and click any widget.",
                ));
                empty.add_css_class("dim-label");
                empty.set_wrap(true);
                empty.set_xalign(0.0);
                nb_box.append(&empty);
                return;
            }
            let open_count = open_notes_count(&list);
            let done_count = list.len().saturating_sub(open_count);
            let show_done = st_p.show_done.get();

            if done_count > 0 {
                let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                let summary =
                    gtk4::Label::new(Some(&format!("{open_count} open · {done_count} done")));
                summary.add_css_class("caption");
                summary.add_css_class("dim-label");
                summary.set_hexpand(true);
                summary.set_xalign(0.0);
                let show_btn = gtk4::ToggleButton::with_label(&format!("Show done ({done_count})"));
                show_btn.add_css_class("flat");
                show_btn.set_active(show_done);
                let st_sd = Rc::clone(&st_p);
                let canvas_sd = canvas_w.clone();
                let slot_sd = Rc::clone(&slot_c);
                show_btn.connect_toggled(move |b| {
                    st_sd.show_done.set(b.is_active());
                    if let Some(c) = canvas_sd.upgrade() {
                        c.queue_draw();
                    }
                    if let Some(ref f) = *slot_sd.borrow() {
                        let f = Rc::clone(f);
                        glib::idle_add_local_once(move || f());
                    }
                });
                bar.append(&summary);
                bar.append(&show_btn);
                nb_box.append(&bar);
            }

            let visible: Vec<ReviewNote> =
                list.into_iter().filter(|n| show_done || !n.done).collect();

            if visible.is_empty() {
                let empty = gtk4::Label::new(Some(&format!(
                    "All {done_count} notes are marked done. Toggle \"Show done\" to view or reopen them."
                )));
                empty.add_css_class("dim-label");
                empty.set_wrap(true);
                empty.set_xalign(0.0);
                nb_box.append(&empty);
            } else {
                let sc = gtk4::ScrolledWindow::new();
                sc.set_max_content_height(320);
                sc.set_propagate_natural_height(true);
                let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                for note in visible {
                    let row = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
                    let top = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
                    let prefix = if note.done { "✓ " } else { "" };
                    let title = gtk4::Label::new(Some(&format!(
                        "{prefix}#{} [{}] {}",
                        note.id,
                        note.category.label(),
                        note.page_title
                    )));
                    title.add_css_class("heading");
                    if note.done {
                        title.add_css_class("dim-label");
                    }
                    title.set_hexpand(true);
                    title.set_xalign(0.0);
                    title.set_ellipsize(gtk4::pango::EllipsizeMode::End);

                    let go = gtk4::Button::with_label("Open");
                    go.add_css_class("flat");
                    let key_c = note.page_key.clone();
                    let nav_row = Rc::clone(&nav_c);
                    let pop_row = pop_w.clone();
                    go.connect_clicked(move |_| {
                        nav_row(&key_c);
                        if let Some(p) = pop_row.upgrade() {
                            p.popdown();
                        }
                    });

                    let done_btn =
                        gtk4::Button::with_label(if note.done { "Reopen" } else { "Done" });
                    done_btn.add_css_class("flat");
                    let id_dn = note.id;
                    let target_done = !note.done;
                    let st_dn = Rc::clone(&st_p);
                    let ref_dn = Rc::clone(&ref_c);
                    let toast_dn = toast_w.clone();
                    let slot_dn = Rc::clone(&slot_c);
                    done_btn.connect_clicked(move |_| {
                        let mut next = st_dn.notes.borrow().clone();
                        if !set_note_done(&mut next, id_dn, target_done) {
                            return;
                        }
                        match save_review_notes(&st_dn.review_file, &next) {
                            Ok(()) => {
                                *st_dn.notes.borrow_mut() = next;
                                ref_dn();
                                if let Some(t) = toast_dn.upgrade() {
                                    let msg = if target_done {
                                        format!("Marked review note #{id_dn} done")
                                    } else {
                                        format!("Reopened review note #{id_dn}")
                                    };
                                    t.add_toast(adw::Toast::new(&msg));
                                }
                                if let Some(ref f) = *slot_dn.borrow() {
                                    let f = Rc::clone(f);
                                    glib::idle_add_local_once(move || f());
                                }
                            }
                            Err(e) => {
                                if let Some(t) = toast_dn.upgrade() {
                                    t.add_toast(adw::Toast::new(&format!(
                                        "Failed to update note #{id_dn}: {e}"
                                    )));
                                }
                            }
                        }
                    });

                    let edit = gtk4::Button::with_label("Edit");
                    edit.add_css_class("flat");
                    let note_ed = note.clone();
                    let st_ed = Rc::clone(&st_p);
                    let nav_ed = Rc::clone(&nav_c);
                    let pop_ed = pop_w.clone();
                    let cpop_ed = cpop_w.clone();
                    let cp_title_ed = cp_title_w.clone();
                    let cp_meta_ed = cp_meta_w.clone();
                    let step_ed = step_row_w.clone();
                    let save_ed = save_w.clone();
                    let tv_ed = tv_w.clone();
                    let win_ed = win_w.clone();
                    let cat_ed = cat_btns_w.clone();
                    edit.connect_clicked(move |_| {
                        if let Some(p) = pop_ed.upgrade() {
                            p.popdown();
                        }
                        nav_ed(&note_ed.page_key);
                        st_ed.editing_note_id.set(Some(note_ed.id));
                        st_ed.pending_chain.borrow_mut().clear();
                        *st_ed.pending_target.borrow_mut() = None;
                        if let Some(sr) = step_ed.upgrade() {
                            sr.set_visible(false);
                        }
                        if let Some(t) = cp_title_ed.upgrade() {
                            t.set_text(&format!(
                                "Edit #{} · {} · {}",
                                note_ed.id, note_ed.page_title, note_ed.widget_type
                            ));
                        }
                        let snip = if note_ed.text_snippet.is_empty() {
                            "(no text)".to_string()
                        } else {
                            format!("\"{}\"", collapse_truncate(&note_ed.text_snippet, 48))
                        };
                        if let Some(m) = cp_meta_ed.upgrade() {
                            m.set_text(&format!("{snip}\n{}", note_ed.source_hint));
                        }
                        for (cat, bw) in &cat_ed {
                            if *cat == note_ed.category {
                                if let Some(btn) = bw.upgrade() {
                                    btn.set_active(true);
                                }
                                break;
                            }
                        }
                        st_ed.selected_cat.set(note_ed.category);
                        if let Some(sb) = save_ed.upgrade() {
                            sb.set_label("Update note");
                        }
                        if let Some(cp) = cpop_ed.upgrade() {
                            let [bx, by, bw, bh] = note_ed.bounds;
                            let (max_w, max_h) = win_ed
                                .upgrade()
                                .map(|w| (w.width().max(1), w.height().max(1)))
                                .unwrap_or((1280, 800));
                            let cx = bx.clamp(8, (max_w - 8).max(8));
                            let cy = by.clamp(8, (max_h - 8).max(8));
                            let cw = bw.clamp(1, (max_w - cx).max(1));
                            let ch = bh.clamp(1, (max_h - cy).max(1));
                            let rect = gdk::Rectangle::new(cx, cy, cw, ch);
                            cp.set_pointing_to(Some(&rect));
                            cp.popup();
                        }
                        if let Some(tv) = tv_ed.upgrade() {
                            tv.buffer().set_text(&note_ed.comment);
                            tv.grab_focus();
                        }
                    });

                    let del = gtk4::Button::with_label("Delete");
                    del.add_css_class("flat");
                    let id_del = note.id;
                    let st_del = Rc::clone(&st_p);
                    let ref_del = Rc::clone(&ref_c);
                    let toast_del = toast_w.clone();
                    let slot_del = Rc::clone(&slot_c);
                    del.connect_clicked(move |_| {
                        let mut next = st_del.notes.borrow().clone();
                        next.retain(|n| n.id != id_del);
                        match save_review_notes(&st_del.review_file, &next) {
                            Ok(()) => {
                                *st_del.notes.borrow_mut() = next;
                                ref_del();
                                if let Some(t) = toast_del.upgrade() {
                                    t.add_toast(adw::Toast::new(&format!(
                                        "Deleted review note #{id_del}"
                                    )));
                                }
                                if let Some(ref f) = *slot_del.borrow() {
                                    let f = Rc::clone(f);
                                    glib::idle_add_local_once(move || f());
                                }
                            }
                            Err(e) => {
                                if let Some(t) = toast_del.upgrade() {
                                    t.add_toast(adw::Toast::new(&format!(
                                        "Failed to delete note #{id_del}: {e}"
                                    )));
                                }
                            }
                        }
                    });
                    top.append(&title);
                    top.append(&go);
                    top.append(&done_btn);
                    top.append(&edit);
                    top.append(&del);

                    let desc = gtk4::Label::new(Some(&format!(
                        "{} — {}",
                        note.source_hint,
                        collapse_truncate(&note.comment, 90)
                    )));
                    desc.add_css_class("dim-label");
                    desc.set_wrap(true);
                    desc.set_xalign(0.0);
                    row.append(&top);
                    row.append(&desc);
                    inner.append(&row);
                }
                sc.set_child(Some(&inner));
                nb_box.append(&sc);
            }

            let foot = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            let path_lbl = gtk4::Label::new(Some(&st_p.review_file.display().to_string()));
            path_lbl.add_css_class("dim-label");
            path_lbl.add_css_class("numeric");
            path_lbl.set_hexpand(true);
            path_lbl.set_xalign(0.0);
            path_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
            let clear = gtk4::Button::with_label("Clear all");
            clear.add_css_class("destructive-action");
            let st_clr = Rc::clone(&st_p);
            let ref_clr = Rc::clone(&ref_c);
            let pop_clr = pop_w.clone();
            let toast_clr = toast_w.clone();
            let win_clr = win_w.clone();
            clear.connect_clicked(move |_| {
                if let Some(p) = pop_clr.upgrade() {
                    p.popdown();
                }
                let Some(w) = win_clr.upgrade() else {
                    return;
                };
                let st_go = Rc::clone(&st_clr);
                let ref_go = Rc::clone(&ref_clr);
                let toast_go = toast_clr.clone();
                crate::pages::confirm_dialog(
                    &w,
                    "Clear all review notes?",
                    "This removes all saved review notes from the review file on disk.",
                    "Clear all",
                    true,
                    move || {
                        let empty: Vec<ReviewNote> = Vec::new();
                        match save_review_notes(&st_go.review_file, &empty) {
                            Ok(()) => {
                                st_go.notes.borrow_mut().clear();
                                ref_go();
                                if let Some(t) = toast_go.upgrade() {
                                    t.add_toast(adw::Toast::new("Cleared all review notes"));
                                }
                            }
                            Err(e) => {
                                if let Some(t) = toast_go.upgrade() {
                                    t.add_toast(adw::Toast::new(&format!(
                                        "Failed to clear notes: {e}"
                                    )));
                                }
                            }
                        }
                    },
                );
            });
            foot.append(&path_lbl);
            foot.append(&clear);
            nb_box.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));
            nb_box.append(&foot);
        });
        *rebuild_slot.borrow_mut() = Some(Rc::clone(&rebuild));
        notes_pop.connect_show(move |_| rebuild());
    }

    let do_save = {
        let st_s = Rc::clone(&state);
        let tv_w = text_view.downgrade();
        let pop_w = comment_pop.downgrade();
        let get_page_s = Rc::clone(&get_active_page);
        let win_w = win.downgrade();
        let toast_w = toast_overlay.downgrade();
        let ref_s = Rc::clone(&refresh_notes_count);
        Rc::new(move || {
            let Some(tv) = tv_w.upgrade() else {
                return;
            };
            let buf = tv.buffer();
            let comment = buf
                .text(&buf.start_iter(), &buf.end_iter(), false)
                .trim()
                .to_string();
            if comment.is_empty() {
                if let Some(t) = toast_w.upgrade() {
                    t.add_toast(adw::Toast::new("Write a short comment before saving"));
                }
                return;
            }
            if let Some(edit_id) = st_s.editing_note_id.get() {
                let mut next = st_s.notes.borrow().clone();
                if !update_note_in_place(&mut next, edit_id, st_s.selected_cat.get(), comment) {
                    if let Some(t) = toast_w.upgrade() {
                        t.add_toast(adw::Toast::new(&format!(
                            "Note #{edit_id} no longer exists"
                        )));
                    }
                    st_s.editing_note_id.set(None);
                    if let Some(p) = pop_w.upgrade() {
                        p.popdown();
                    }
                    return;
                }
                let save_res = save_review_notes(&st_s.review_file, &next);
                if save_res.is_ok() {
                    st_s.editing_note_id.set(None);
                    *st_s.notes.borrow_mut() = next;
                    buf.set_text("");
                    ref_s();
                    if let Some(p) = pop_w.upgrade() {
                        p.popdown();
                    }
                }
                if let Some(t) = toast_w.upgrade() {
                    match save_res {
                        Ok(()) => t.add_toast(adw::Toast::new(&format!(
                            "Updated #{edit_id} in {}",
                            st_s.review_file.display()
                        ))),
                        Err(e) => {
                            t.add_toast(adw::Toast::new(&format!("Failed to update note: {e}")))
                        }
                    }
                }
                return;
            }
            let Some(target) = st_s.pending_target.borrow_mut().take() else {
                return;
            };
            st_s.pending_chain.borrow_mut().clear();
            let (page_key, page_title) = {
                let stored = st_s.pending_page.borrow().clone();
                if stored.0.is_empty() {
                    get_page_s()
                } else {
                    stored
                }
            };
            let id = st_s.next_id.get();
            let win_size = win_w
                .upgrade()
                .map(|w| [w.width(), w.height()])
                .unwrap_or([0, 0]);
            let note = ReviewNote {
                id,
                page_key,
                page_title,
                source_hint: target.source_hint,
                widget_type: target.widget_type,
                widget_name: target.widget_name,
                css_classes: target.css_classes,
                text_snippet: target.text_snippet,
                widget_path: target.widget_path,
                bounds: target.bounds,
                window_size: win_size,
                color_scheme: if is_dark() { "dark" } else { "light" }.into(),
                category: st_s.selected_cat.get(),
                comment,
                done: false,
            };
            let mut next = st_s.notes.borrow().clone();
            next.push(note);
            let save_res = save_review_notes(&st_s.review_file, &next);
            if save_res.is_ok() {
                st_s.next_id.set(id + 1);
                *st_s.notes.borrow_mut() = next;
                buf.set_text("");
                ref_s();
                if let Some(p) = pop_w.upgrade() {
                    p.popdown();
                }
            }
            if let Some(t) = toast_w.upgrade() {
                match save_res {
                    Ok(()) => t.add_toast(adw::Toast::new(&format!(
                        "Saved #{id} to {}",
                        st_s.review_file.display()
                    ))),
                    Err(e) => t.add_toast(adw::Toast::new(&format!("Failed to save note: {e}"))),
                }
            }
        })
    };

    {
        let pop_w = comment_pop.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(p) = pop_w.upgrade() {
                p.popdown();
            }
        });
    }
    {
        let ds = Rc::clone(&do_save);
        save_btn.connect_clicked(move |_| ds());
    }
    // Ctrl+Enter saves immediately from TextView
    {
        let key_tv = gtk4::EventControllerKey::new();
        key_tv.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let ds = Rc::clone(&do_save);
        key_tv.connect_key_pressed(move |_, key, _, mods| {
            if mods.contains(gdk::ModifierType::CONTROL_MASK)
                && matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
            {
                ds();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        text_view.add_controller(key_tv);
    }

    // Highlight toggle button
    {
        let st_t = Rc::clone(&state);
        let to_w = toast_overlay.downgrade();
        let bar_w = review_bar.downgrade();
        let canvas_w = canvas.downgrade();
        pick_btn.connect_toggled(move |b| {
            let active = b.is_active();
            st_t.pick_mode.set(active);
            st_t.ancestor_depth.set(0);
            if !active {
                *st_t.hovered.borrow_mut() = None;
            }
            if let Some(bar) = bar_w.upgrade() {
                if active {
                    bar.add_css_class("review-bar-active");
                } else {
                    bar.remove_css_class("review-bar-active");
                }
            }
            if let Some(to) = to_w.upgrade() {
                if active {
                    to.set_cursor_from_name(Some("crosshair"));
                } else {
                    to.set_cursor_from_name(None);
                }
            }
            if let Some(c) = canvas_w.upgrade() {
                c.queue_draw();
            }
        });
    }

    // Copy Markdown button
    {
        let st_c = Rc::clone(&state);
        let win_w = win.downgrade();
        let toast_w = toast_overlay.downgrade();
        copy_btn.connect_clicked(move |_| {
            let notes = st_c.notes.borrow();
            let include_done = st_c.show_done.get();
            let md = format_review_markdown_filtered(&notes, include_done);
            let n = if include_done {
                notes.len()
            } else {
                open_notes_count(&notes)
            };
            if let Some(w) = win_w.upgrade() {
                gtk4::prelude::WidgetExt::display(&w)
                    .clipboard()
                    .set_text(&md);
            }
            if let Some(t) = toast_w.upgrade() {
                t.add_toast(adw::Toast::new(&format!(
                    "Copied {n} note{} (saved in {})",
                    if n == 1 { "" } else { "s" },
                    st_c.review_file.display()
                )));
            }
        });
    }

    // Helper closure to refresh hover target from pointer position
    let update_hover = {
        let st_h = Rc::clone(&state);
        let overlay_w = overlay.downgrade();
        let pick_root_w = toast_overlay.downgrade();
        let bar_w = review_bar.downgrade();
        let cpop_w = comment_pop.downgrade();
        let npop_w = notes_pop.downgrade();
        let get_page_h = Rc::clone(&get_active_page);
        let canvas_h = canvas.downgrade();
        Rc::new(move |x: f64, y: f64| {
            if !st_h.pick_mode.get()
                || cpop_w.upgrade().is_some_and(|p| p.is_visible())
                || npop_w.upgrade().is_some_and(|p| p.is_visible())
            {
                return;
            }
            let (Some(ov), Some(pr), Some(bar)) =
                (overlay_w.upgrade(), pick_root_w.upgrade(), bar_w.upgrade())
            else {
                return;
            };
            let ov_w: gtk4::Widget = ov.upcast();
            if point_in_widget(&bar.upcast(), &ov_w, x, y) {
                *st_h.hovered.borrow_mut() = None;
                if let Some(c) = canvas_h.upgrade() {
                    c.queue_draw();
                }
                return;
            }
            st_h.last_xy.set(Some((x, y)));
            let (page_key, _) = get_page_h();
            let picked = pick_target_widget(&pr.upcast(), x, y, st_h.ancestor_depth.get())
                .and_then(|w| snapshot_target(&w, &ov_w, &page_key));
            *st_h.hovered.borrow_mut() = picked;
            if let Some(c) = canvas_h.upgrade() {
                c.queue_draw();
            }
        })
    };

    // Capture motion & clear hover when pointer leaves the window
    {
        let motion = gtk4::EventControllerMotion::new();
        motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let uh = Rc::clone(&update_hover);
        let st_l = Rc::clone(&state);
        let cpop_l = comment_pop.downgrade();
        let canvas_l = canvas.downgrade();
        motion.connect_motion(move |_, x, y| uh(x, y));
        motion.connect_leave(move |_| {
            if cpop_l.upgrade().is_some_and(|p| p.is_visible()) {
                return;
            }
            if st_l.hovered.borrow_mut().take().is_some() {
                if let Some(c) = canvas_l.upgrade() {
                    c.queue_draw();
                }
            }
        });
        overlay.add_controller(motion);
    }

    // Only Shift/Ctrl + scroll wheel changes ancestor depth so normal scrolling keeps working
    {
        let scroll = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
        scroll.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let st_sc = Rc::clone(&state);
        let uh = Rc::clone(&update_hover);
        let pop_w = comment_pop.downgrade();
        let npop_w = notes_pop.downgrade();
        scroll.connect_scroll(move |ctl, _, dy| {
            let mod_held = ctl
                .current_event_state()
                .intersects(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::CONTROL_MASK);
            if !st_sc.pick_mode.get()
                || !mod_held
                || pop_w.upgrade().is_some_and(|p| p.is_visible())
                || npop_w.upgrade().is_some_and(|p| p.is_visible())
            {
                return glib::Propagation::Proceed;
            }
            let cur = st_sc.ancestor_depth.get();
            let next = if dy < 0.0 {
                cur.saturating_add(1).min(MAX_CHAIN_DEPTH)
            } else if dy > 0.0 {
                cur.saturating_sub(1)
            } else {
                cur
            };
            st_sc.ancestor_depth.set(next);
            if let Some((x, y)) = st_sc.last_xy.get() {
                uh(x, y);
            }
            glib::Propagation::Stop
        });
        overlay.add_controller(scroll);
    }

    // Capture click in Highlight mode to open inline comment popover without clicking app buttons
    {
        let click = gtk4::GestureClick::new();
        click.set_button(1);
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let st_cl = Rc::clone(&state);
        let ov_w = overlay.downgrade();
        let pr_w = toast_overlay.downgrade();
        let bar_w = review_bar.downgrade();
        let pop_w = comment_pop.downgrade();
        let npop_w = notes_pop.downgrade();
        let save_w = save_btn.downgrade();
        let tv_w = text_view.downgrade();
        let get_page_cl = Rc::clone(&get_active_page);
        let apply = Rc::clone(&apply_chain_selection);
        click.connect_pressed(move |g, _, x, y| {
            if !st_cl.pick_mode.get()
                || pop_w.upgrade().is_some_and(|p| p.is_visible())
                || npop_w.upgrade().is_some_and(|p| p.is_visible())
            {
                return;
            }
            let (Some(ov), Some(pr), Some(bar), Some(pop_c)) = (
                ov_w.upgrade(),
                pr_w.upgrade(),
                bar_w.upgrade(),
                pop_w.upgrade(),
            ) else {
                return;
            };
            let ov_widget: gtk4::Widget = ov.upcast();
            if point_in_widget(&bar.upcast(), &ov_widget, x, y) {
                return;
            }
            let (page_key, page_title) = get_page_cl();
            let chain = collect_target_chain(&pr.upcast(), &ov_widget, x, y, &page_key);
            if chain.is_empty() {
                return;
            }
            g.set_state(gtk4::EventSequenceState::Claimed);
            let idx = st_cl.ancestor_depth.get().min(chain.len() - 1);
            st_cl.editing_note_id.set(None);
            *st_cl.pending_page.borrow_mut() = (page_key, page_title);
            *st_cl.pending_chain.borrow_mut() = chain;
            if let Some(sb) = save_w.upgrade() {
                sb.set_label("Save note");
            }
            apply(idx);
            pop_c.popup();
            if let Some(tv) = tv_w.upgrade() {
                tv.buffer().set_text("");
                tv.grab_focus();
            }
        });
        overlay.add_controller(click);
    }

    // Keyboard shortcuts: Ctrl+Shift+P toggles Highlight mode, [ / ] adjust depth, Esc cancels
    {
        let key_ctl = gtk4::EventControllerKey::new();
        key_ctl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let st_k = Rc::clone(&state);
        let pick_btn_w = pick_btn.downgrade();
        let pop_w = comment_pop.downgrade();
        let npop_w = notes_pop.downgrade();
        let uh = Rc::clone(&update_hover);
        key_ctl.connect_key_pressed(move |_, key, _, mods| {
            let ctrl_shift = mods.contains(gdk::ModifierType::CONTROL_MASK)
                && mods.contains(gdk::ModifierType::SHIFT_MASK);
            if ctrl_shift && matches!(key, gdk::Key::p | gdk::Key::P) {
                if let Some(pb) = pick_btn_w.upgrade() {
                    pb.set_active(!pb.is_active());
                }
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape {
                if let Some(p) = npop_w.upgrade() {
                    if p.is_visible() {
                        p.popdown();
                        return glib::Propagation::Stop;
                    }
                }
                if let Some(p) = pop_w.upgrade() {
                    if p.is_visible() {
                        p.popdown();
                        return glib::Propagation::Stop;
                    }
                }
                if st_k.pick_mode.get() {
                    if let Some(pb) = pick_btn_w.upgrade() {
                        pb.set_active(false);
                    }
                    return glib::Propagation::Stop;
                }
            }
            if st_k.pick_mode.get()
                && !pop_w.upgrade().is_some_and(|p| p.is_visible())
                && !npop_w.upgrade().is_some_and(|p| p.is_visible())
            {
                if key == gdk::Key::bracketleft {
                    st_k.ancestor_depth.set(
                        st_k.ancestor_depth
                            .get()
                            .saturating_add(1)
                            .min(MAX_CHAIN_DEPTH),
                    );
                    if let Some((x, y)) = st_k.last_xy.get() {
                        uh(x, y);
                    }
                    return glib::Propagation::Stop;
                }
                if key == gdk::Key::bracketright {
                    st_k.ancestor_depth
                        .set(st_k.ancestor_depth.get().saturating_sub(1));
                    if let Some((x, y)) = st_k.last_xy.get() {
                        uh(x, y);
                    }
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        overlay.add_controller(key_ctl);
    }

    // Unparent manually attached popover and clear draw/rebuild closures before overlay finalizes
    {
        let pop_w = comment_pop.downgrade();
        let canvas_w = canvas.downgrade();
        let slot_d = Rc::clone(&rebuild_slot);
        win.connect_destroy(move |_| {
            slot_d.borrow_mut().take();
            if let Some(p) = pop_w.upgrade() {
                p.unparent();
            }
            if let Some(c) = canvas_w.upgrade() {
                c.set_draw_func(|_, _, _, _| {});
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewmodels::NAV_ENTRIES;
    use tempfile::tempdir;

    #[test]
    fn page_source_hint_covers_all_nav_entries_and_shell_chrome() {
        for entry in &NAV_ENTRIES {
            let hint = page_source_hint(entry.key, "Box.tile > Label");
            assert!(
                hint.starts_with("crates/asusius-gui/src/pages/") && hint.ends_with(".rs"),
                "unexpected hint {hint} for {}",
                entry.key
            );
        }
        assert_eq!(
            page_source_hint("dashboard", "ListBox.navigation-sidebar > ListBoxRow"),
            "crates/asusius-gui/src/shell.rs"
        );
        assert_eq!(
            page_source_hint("memory", "HeaderBar.titlebar > Button"),
            "crates/asusius-gui/src/shell.rs"
        );
    }

    #[test]
    fn format_save_and_load_review_notes_roundtrip() {
        let td = tempdir().unwrap();
        let md_path = td.path().join("notes/review.md");
        let notes = vec![
            ReviewNote {
                id: 1,
                page_key: "dashboard".into(),
                page_title: "Dashboard".into(),
                source_hint: "crates/asusius-gui/src/pages/dashboard.rs".into(),
                widget_type: "GtkLabel".into(),
                widget_name: "GtkLabel".into(),
                css_classes: vec!["hero-temp-val".into()],
                text_snippet: "55 °C".into(),
                widget_path: "Box.tile > Label.hero-temp-val".into(),
                bounds: [260, 210, 84, 38],
                window_size: [1280, 800],
                color_scheme: "dark".into(),
                category: ReviewCategory::Design,
                comment: "Tighten spacing beneath the temperature readout".into(),
                done: false,
            },
            ReviewNote {
                id: 2,
                page_key: "memory".into(),
                page_title: "Memory".into(),
                source_hint: "crates/asusius-gui/src/pages/memory.rs".into(),
                widget_type: "GtkButton".into(),
                widget_name: "GtkButton".into(),
                css_classes: vec![],
                text_snippet: "Breakdown".into(),
                widget_path: "Box > Button".into(),
                bounds: [320, 340, 100, 34],
                window_size: [1280, 800],
                color_scheme: "light".into(),
                category: ReviewCategory::Bug,
                comment: "Clipped at narrow width".into(),
                done: false,
            },
        ];

        save_review_notes(&md_path, &notes).unwrap();
        let md = fs::read_to_string(&md_path).unwrap();
        assert!(md.contains("#1 [Design] Dashboard (`crates/asusius-gui/src/pages/dashboard.rs`)"));
        assert!(md.contains("Tighten spacing beneath the temperature readout"));
        assert!(md.contains("#2 [Bug] Memory (`crates/asusius-gui/src/pages/memory.rs`)"));
        assert!(md.contains("(260, 210, 84×38)"));

        let reloaded = load_review_notes(&md_path);
        assert_eq!(reloaded, notes);
    }

    #[test]
    fn empty_review_notes_markdown_is_explicit() {
        let md = format_review_markdown(&[]);
        assert!(md.contains("No review notes recorded yet."));
    }

    #[test]
    fn sidecar_json_path_never_collides_with_json_input() {
        let td = tempdir().unwrap();
        let json_input = td.path().join("notes.json");
        let sidecar = sidecar_json_path(&json_input);
        assert_ne!(sidecar, json_input);

        let notes = vec![ReviewNote {
            id: 1,
            page_key: "gpu".into(),
            page_title: "GPU mode".into(),
            source_hint: "crates/asusius-gui/src/pages/gpu.rs".into(),
            widget_type: "GtkButton".into(),
            widget_name: "GtkButton".into(),
            css_classes: vec![],
            text_snippet: "Switch…".into(),
            widget_path: "Box > Button".into(),
            bounds: [10, 20, 80, 32],
            window_size: [1280, 800],
            color_scheme: "dark".into(),
            category: ReviewCategory::Fix,
            comment: "Check spacing".into(),
            done: false,
        }];
        save_review_notes(&json_input, &notes).unwrap();
        assert!(fs::read_to_string(&json_input)
            .unwrap()
            .contains("# Asusius Live UI Review Notes"));
        assert_eq!(load_review_notes(&json_input), notes);
    }

    #[test]
    fn save_review_notes_refuses_symlink_target() {
        let td = tempdir().unwrap();
        let real_target = td.path().join("victim.txt");
        fs::write(&real_target, "untouched").unwrap();
        let md_link = td.path().join("review.md");
        std::os::unix::fs::symlink(&real_target, &md_link).unwrap();

        let err = save_review_notes(&md_link, &[]).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(fs::read_to_string(&real_target).unwrap(), "untouched");

        let md_ok = td.path().join("review2.md");
        let json_link = sidecar_json_path(&md_ok);
        std::os::unix::fs::symlink(&real_target, &json_link).unwrap();
        let err = save_review_notes(&md_ok, &[]).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(fs::read_to_string(&real_target).unwrap(), "untouched");
    }

    #[test]
    fn format_review_markdown_indents_multiline_comment() {
        let notes = vec![ReviewNote {
            id: 3,
            page_key: "dashboard".into(),
            page_title: "Dashboard".into(),
            source_hint: "crates/asusius-gui/src/pages/dashboard.rs".into(),
            widget_type: "GtkLabel".into(),
            widget_name: "GtkLabel".into(),
            css_classes: vec![],
            text_snippet: "CPU".into(),
            widget_path: "Box > Label".into(),
            bounds: [1, 2, 3, 4],
            window_size: [1280, 800],
            color_scheme: "light".into(),
            category: ReviewCategory::Copy,
            comment: "First line\nSecond line".into(),
            done: false,
        }];
        let md = format_review_markdown(&notes);
        assert!(md.contains("- **Comment:** First line\n  Second line\n"));
    }

    #[test]
    fn step_chain_index_clamps_within_bounds() {
        assert_eq!(step_chain_index(0, 0, 1), 0);
        assert_eq!(step_chain_index(0, 0, -1), 0);
        assert_eq!(step_chain_index(0, 5, -1), 0);
        assert_eq!(step_chain_index(0, 5, 1), 1);
        assert_eq!(step_chain_index(3, 5, 1), 4);
        assert_eq!(step_chain_index(4, 5, 1), 4);
        assert_eq!(step_chain_index(4, 5, -1), 3);
        assert_eq!(step_chain_index(10, 3, 0), 2);
    }

    #[test]
    fn update_note_in_place_updates_category_and_comment_preserving_metadata() {
        let mut notes = vec![ReviewNote {
            id: 7,
            page_key: "gpu".into(),
            page_title: "GPU mode".into(),
            source_hint: "crates/asusius-gui/src/pages/gpu.rs".into(),
            widget_type: "GtkButton".into(),
            widget_name: "switch-btn".into(),
            css_classes: vec!["suggested-action".into()],
            text_snippet: "Switch…".into(),
            widget_path: "Box > Button".into(),
            bounds: [12, 34, 90, 36],
            window_size: [1280, 800],
            color_scheme: "dark".into(),
            category: ReviewCategory::Fix,
            comment: "Old wording".into(),
            done: false,
        }];
        let before_bounds = notes[0].bounds;
        assert!(!update_note_in_place(
            &mut notes,
            99,
            ReviewCategory::Bug,
            "Missing".into()
        ));
        assert!(update_note_in_place(
            &mut notes,
            7,
            ReviewCategory::Design,
            "Refined copy".into()
        ));
        assert_eq!(notes[0].category, ReviewCategory::Design);
        assert_eq!(notes[0].comment, "Refined copy");
        assert_eq!(notes[0].bounds, before_bounds);
        assert_eq!(notes[0].page_key, "gpu");
        assert_eq!(notes[0].source_hint, "crates/asusius-gui/src/pages/gpu.rs");
    }

    fn sample_note(id: usize, done: bool) -> ReviewNote {
        ReviewNote {
            id,
            page_key: "cpu".into(),
            page_title: "Processor".into(),
            source_hint: "crates/asusius-gui/src/pages/cpu.rs".into(),
            widget_type: "GtkLabel".into(),
            widget_name: "GtkLabel".into(),
            css_classes: vec![],
            text_snippet: "Utilisation".into(),
            widget_path: "Box > Label".into(),
            bounds: [10, 20, 80, 24],
            window_size: [1280, 800],
            color_scheme: "dark".into(),
            category: ReviewCategory::Design,
            comment: format!("Note {id}"),
            done,
        }
    }

    #[test]
    fn done_field_defaults_false_for_legacy_json() {
        let legacy = r#"[{
            "id": 1,
            "page_key": "dashboard",
            "page_title": "Dashboard",
            "source_hint": "crates/asusius-gui/src/pages/dashboard.rs",
            "widget_type": "GtkLabel",
            "widget_name": "GtkLabel",
            "css_classes": [],
            "text_snippet": "CPU",
            "widget_path": "Box > Label",
            "bounds": [0, 0, 10, 10],
            "window_size": [1280, 800],
            "color_scheme": "dark",
            "category": "fix",
            "comment": "Legacy note"
        }]"#;
        let parsed: Vec<ReviewNote> = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(!parsed[0].done);
    }

    #[test]
    fn set_note_done_and_open_notes_count_toggle_cleanly() {
        let mut notes = vec![sample_note(1, false), sample_note(2, false)];
        assert_eq!(open_notes_count(&notes), 2);
        assert!(!set_note_done(&mut notes, 99, true));
        assert!(set_note_done(&mut notes, 1, true));
        assert_eq!(open_notes_count(&notes), 1);
        assert!(set_note_done(&mut notes, 2, true));
        assert_eq!(open_notes_count(&notes), 0);
        assert!(set_note_done(&mut notes, 1, false));
        assert_eq!(open_notes_count(&notes), 1);
    }

    #[test]
    fn format_review_markdown_separates_resolved_done_notes_and_filters() {
        let notes = vec![sample_note(1, false), sample_note(2, true)];
        let full = format_review_markdown(&notes);
        assert!(full.contains("## #1 [Design] Processor"));
        assert!(full.contains("## Resolved (Done)"));
        assert!(full.contains("### #2 [Done · Design] Processor"));

        let open_only = format_review_markdown_filtered(&notes, false);
        assert!(open_only.contains("## #1 [Design] Processor"));
        assert!(!open_only.contains("Resolved (Done)"));
        assert!(!open_only.contains("#2 [Done"));

        let all_done = vec![sample_note(3, true)];
        let none_open = format_review_markdown_filtered(&all_done, false);
        assert!(none_open.contains("No open review notes."));
    }
}
