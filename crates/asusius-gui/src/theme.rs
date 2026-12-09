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
pub const ICON_SYMBOLIC_SVG: &[u8] = include_bytes!(
    "../resources/icons/hicolor/scalable/apps/io.github.hamzagouda.Asusius-symbolic.svg"
);

static MONO_FAMILY: OnceLock<String> = OnceLock::new();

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

thread_local! {
    static FONT_CACHE: RefCell<HashMap<(u32, bool), pango::FontDescription>> = RefCell::new(HashMap::new());
}

/// Cached Pango monospace `FontDescription` (tenth-of-pt quantized key).
pub fn mono_font_desc(size_pt: f64, bold: bool) -> pango::FontDescription {
    let key = ((size_pt.clamp(6.0, 48.0) * 10.0).round() as u32, bold);
    FONT_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(existing) = map.get(&key) {
            return existing.clone();
        }
        let fam = mono_family();
        let weight = if bold { "Bold " } else { "" };
        let desc = pango::FontDescription::from_string(&format!("{fam} {weight}{size_pt}"));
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
    for candidate in [
        concat!(env!("CARGO_MANIFEST_DIR"), "/resources/icons"),
        "/usr/share/icons",
    ] {
        if Path::new(candidate).is_dir() {
            theme.add_search_path(candidate);
        }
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

pub fn app_icon_texture() -> Option<gdk::MemoryTexture> {
    let bytes = glib::Bytes::from_static(ICON_SVG);
    let stream = gtk4::gio::MemoryInputStream::from_bytes(&bytes);
    let pixbuf = gtk4::gdk_pixbuf::Pixbuf::from_stream_at_scale(
        &stream,
        96,
        96,
        true,
        gtk4::gio::Cancellable::NONE,
    )
    .ok()?;
    let has_alpha = pixbuf.has_alpha();
    let format = if has_alpha {
        gdk::MemoryFormat::R8g8b8a8
    } else {
        gdk::MemoryFormat::R8g8b8
    };
    let stride = pixbuf.rowstride() as usize;
    let width = pixbuf.width();
    let height = pixbuf.height();
    let data = pixbuf.read_pixel_bytes();
    Some(gdk::MemoryTexture::new(
        width, height, format, &data, stride,
    ))
}

#[allow(dead_code)]
pub struct ThemeStyles {
    display: gdk::Display,
    base: gtk4::CssProvider,
    dark: gtk4::CssProvider,
    popover: gtk4::CssProvider,
    popover_dark: gtk4::CssProvider,
    dark_on: Rc<RefCell<bool>>,
    notify_id: glib::SignalHandlerId,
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

        let prio_app = gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION;
        let prio_pop = gtk4::STYLE_PROVIDER_PRIORITY_USER + 1;
        gtk4::style_context_add_provider_for_display(display, &base, prio_app);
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
                    gtk4::style_context_add_provider_for_display(&display, &dark, prio_app + 1);
                    gtk4::style_context_add_provider_for_display(
                        &display,
                        &popover_dark,
                        prio_pop + 1,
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
            notify_id,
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
