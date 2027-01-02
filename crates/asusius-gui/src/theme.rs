// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Bordeaux theme stylesheets, cached Pango font descriptions, icon registration,
//! and leak-free `map`/`unmap` dark-mode redraw hooks.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;

use gtk4::gdk;
use gtk4::glib;
use gtk4::pango;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::palette::ChartPalette;

pub const APP_ID: &str = "io.github.hamzagouda.Asusius";

const STYLE_CSS: &str = include_str!("../resources/style.css");
const STYLE_DARK_CSS: &str = include_str!("../resources/style-dark.css");
const POPOVER_CSS: &str = include_str!("../resources/style-popover.css");
const POPOVER_DARK_CSS: &str = include_str!("../resources/style-popover-dark.css");
const MONITOR_CSS: &str = include_str!("../resources/monitor.css");
const SYSTEM_CSS: &str = include_str!("../resources/system.css");

pub const ICON_SVG: &[u8] =
    include_bytes!("../resources/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius.svg");
pub const ICON_PNG: &[u8] =
    include_bytes!("../resources/icons/hicolor/128x128/apps/io.github.hamzagouda.Asusius.png");
pub const ICON_SYMBOLIC_SVG: &[u8] = include_bytes!(
    "../resources/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg"
);

static MONO_FAMILY: OnceLock<String> = OnceLock::new();
static UI_SANS_FAMILY: OnceLock<String> = OnceLock::new();

pub fn mono_family() -> &'static str {
    MONO_FAMILY.get_or_init(|| {
        let fm = pangocairo::FontMap::default();
        let has_geist = fm
            .list_families()
            .into_iter()
            .any(|f| f.name() == "Geist Mono");
        if has_geist {
            "Geist Mono".into()
        } else {
            "monospace".into()
        }
    })
}

pub fn ui_sans_family() -> &'static str {
    UI_SANS_FAMILY.get_or_init(|| {
        gtk4::Settings::default()
            .and_then(|s| s.gtk_font_name())
            .and_then(|name| {
                let desc = pango::FontDescription::from_string(&name);
                desc.family()
                    .map(|f| f.to_string())
                    .filter(|f| !f.trim().is_empty())
            })
            .unwrap_or_else(|| "Sans".into())
    })
}

thread_local! {
    static FONT_CACHE: RefCell<HashMap<(bool, u32, bool), pango::FontDescription>> = RefCell::new(HashMap::new());
    static ICON_CACHE: RefCell<Option<Option<gdk::Texture>>> = const { RefCell::new(None) };
}

/// Cached Pango monospace `FontDescription` snapped to 3 canonical tiers (7.5 / 9 / 10 pt)
/// so Pango/Cairo/Pixman share one small set of scaled font faces across all pages.
pub fn mono_font_desc(size_pt: f64, bold: bool) -> pango::FontDescription {
    let snapped: f64 = if size_pt <= 7.8 {
        7.5
    } else if size_pt <= 9.6 {
        9.0
    } else {
        10.0
    };
    let key = (true, (snapped * 10.0).round() as u32, bold);
    FONT_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(existing) = map.get(&key) {
            return existing.clone();
        }
        let fam = mono_family();
        let weight = if bold { "Bold " } else { "" };
        let desc = pango::FontDescription::from_string(&format!("{fam} {weight}{snapped}"));
        map.insert(key, desc.clone());
        desc
    })
}

/// Cached Pango UI sans `FontDescription` snapped to 9 / 10 pt tiers using the active GTK UI font family.
pub fn sans_font_desc(size_pt: f64, bold: bool) -> pango::FontDescription {
    let snapped: f64 = if size_pt <= 9.6 { 9.0 } else { 10.0 };
    let key = (false, (snapped * 10.0).round() as u32, bold);
    FONT_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(existing) = map.get(&key) {
            return existing.clone();
        }
        let fam = ui_sans_family();
        let weight = if bold { "Bold " } else { "" };
        let desc = pango::FontDescription::from_string(&format!("{fam} {weight}{snapped}"));
        map.insert(key, desc.clone());
        desc
    })
}

pub fn is_dark() -> bool {
    adw::StyleManager::default().is_dark()
}

pub fn palette() -> &'static ChartPalette {
    ChartPalette::for_dark(is_dark())
}

pub fn new_layout(cr: &gtk4::cairo::Context) -> pango::Layout {
    pangocairo::functions::create_layout(cr)
}

pub fn register_icons(display: &gdk::Display) {
    let theme = gtk4::IconTheme::for_display(display);
    let local_icons = concat!(env!("CARGO_MANIFEST_DIR"), "/resources/icons");
    if Path::new(local_icons).is_dir() {
        theme.add_search_path(local_icons);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for rel in ["icons", "../share/icons", "../share/asusius/icons"] {
                let p = dir.join(rel);
                if p.is_dir() {
                    theme.add_search_path(p);
                }
            }
        }
    }
}

pub fn app_icon_texture() -> Option<gdk::Texture> {
    ICON_CACHE.with(|cell| {
        if let Some(ref cached) = *cell.borrow() {
            return cached.clone();
        }
        let decoded = decode_app_icon_texture();
        *cell.borrow_mut() = Some(decoded.clone());
        decoded
    })
}

fn decode_app_icon_texture() -> Option<gdk::Texture> {
    let bytes = glib::Bytes::from_static(ICON_PNG);
    gdk::Texture::from_bytes(&bytes).ok()
}

pub struct ThemeStyles {
    display: gdk::Display,
    base: gtk4::CssProvider,
    dark: gtk4::CssProvider,
    popover: gtk4::CssProvider,
    popover_dark: gtk4::CssProvider,
    dark_on: Rc<RefCell<bool>>,
    notify_id: Option<glib::SignalHandlerId>,
}

impl Drop for ThemeStyles {
    fn drop(&mut self) {
        if let Some(id) = self.notify_id.take() {
            adw::StyleManager::default().disconnect(id);
        }
        gtk4::style_context_remove_provider_for_display(&self.display, &self.base);
        gtk4::style_context_remove_provider_for_display(&self.display, &self.popover);
        if *self.dark_on.borrow() {
            gtk4::style_context_remove_provider_for_display(&self.display, &self.dark);
            gtk4::style_context_remove_provider_for_display(&self.display, &self.popover_dark);
            *self.dark_on.borrow_mut() = false;
        }
    }
}

impl ThemeStyles {
    pub fn install(display: &gdk::Display) -> Rc<Self> {
        register_icons(display);
        let mono = mono_family();
        let base_str = format!(
            "{}\n{}\n{}",
            STYLE_CSS.replace("@MONO@", mono),
            MONITOR_CSS.replace("@MONO@", mono),
            SYSTEM_CSS.replace("@MONO@", mono),
        );
        let base = gtk4::CssProvider::new();
        base.load_from_string(&base_str);

        let dark = gtk4::CssProvider::new();
        dark.load_from_string(STYLE_DARK_CSS);

        let popover = gtk4::CssProvider::new();
        popover.load_from_string(POPOVER_CSS);

        let popover_dark = gtk4::CssProvider::new();
        popover_dark.load_from_string(POPOVER_DARK_CSS);

        // Install above GTK_STYLE_PROVIDER_PRIORITY_USER (800) so Asusius's own
        // Merlot-Day (Light) and Night palettes always win over desktop ~/.config/gtk-4.0/gtk.css
        // rules that GTK4 loads unconditionally even under AdwColorScheme::ForceLight.
        let prio_base = gtk4::STYLE_PROVIDER_PRIORITY_USER + 1;
        let prio_dark = gtk4::STYLE_PROVIDER_PRIORITY_USER + 2;
        let prio_pop = gtk4::STYLE_PROVIDER_PRIORITY_USER + 3;
        let prio_pop_dark = gtk4::STYLE_PROVIDER_PRIORITY_USER + 4;
        gtk4::style_context_add_provider_for_display(display, &base, prio_base);
        gtk4::style_context_add_provider_for_display(display, &popover, prio_pop);

        let dark_on = Rc::new(RefCell::new(false));
        let sync = {
            let display = display.clone();
            let dark = dark.clone();
            let popover_dark = popover_dark.clone();
            let dark_on = Rc::clone(&dark_on);
            move || {
                let want = is_dark();
                let mut cur = dark_on.borrow_mut();
                if want && !*cur {
                    gtk4::style_context_add_provider_for_display(&display, &dark, prio_dark);
                    gtk4::style_context_add_provider_for_display(
                        &display,
                        &popover_dark,
                        prio_pop_dark,
                    );
                } else if !want && *cur {
                    gtk4::style_context_remove_provider_for_display(&display, &dark);
                    gtk4::style_context_remove_provider_for_display(&display, &popover_dark);
                }
                *cur = want;
            }
        };
        sync();
        let notify_id = adw::StyleManager::default().connect_dark_notify(move |_| {
            sync();
        });

        Rc::new(Self {
            display: display.clone(),
            base,
            dark,
            popover,
            popover_dark,
            dark_on,
            notify_id: Some(notify_id),
        })
    }
}

/// Queue redraw on `Adw.StyleManager::dark` changes ONLY while mapped,
/// disconnecting the handler on unmap so destroyed/parked widgets never leak.
pub fn connect_style_redraw(area: &gtk4::DrawingArea) {
    let sig_id: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::new(RefCell::new(None));
    let s1 = Rc::clone(&sig_id);
    area.connect_map(glib::clone!(
        #[weak]
        area,
        move |_| {
            if s1.borrow().is_some() {
                return;
            }
            let id = adw::StyleManager::default().connect_dark_notify(glib::clone!(
                #[weak]
                area,
                move |_| {
                    area.queue_draw();
                }
            ));
            *s1.borrow_mut() = Some(id);
        }
    ));
    let s2 = Rc::clone(&sig_id);
    area.connect_unmap(move |_| {
        if let Some(id) = s2.borrow_mut().take() {
            adw::StyleManager::default().disconnect(id);
        }
    });
}
