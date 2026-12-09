// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! About & Hardware Support Diagnostics page with PII-redacted clipboard export.

use std::collections::BTreeMap;
use std::rc::Rc;

use asusius_core::models::{CapStatus, Capability};
use asusius_core::quirks::{DmiInfo, QuirkRegistry};
use asusius_core::sanitize::{redact_hardware_report, RedactContext};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::lean::{
    resolve_renderer_plan, DEFAULT_EGL_VENDOR_DIRS, DEFAULT_VULKAN_ICD_DIRS, RENDERER_ENV,
};
use crate::pages::{
    action_button, clear_pref_group_rows, esc, pill_label, prefs_scroll_page, set_pill_tone,
    PageContext,
};
use crate::runtime::{DaemonStatus, GuiCommand, GuiEvent};
use crate::shell::PageWidget;
use crate::theme::app_icon_texture;

pub const REPO_URL: &str = "https://github.com/hamza-gouda1/asusius";
pub const ISSUES_URL: &str = "https://github.com/hamza-gouda1/asusius/issues";

pub fn cap_title(c: Capability) -> &'static str {
    match c {
        Capability::Profile => "Power profile",
        Capability::PowerLimits => "Power limits (PPT)",
        Capability::FirmwareAttributes => "Firmware settings",
        Capability::BatteryThreshold => "Battery charge limit",
        Capability::BatteryHealth => "Battery health",
        Capability::GpuMode => "GPU mode (supergfxd)",
        Capability::KbdBrightness => "Keyboard brightness",
        Capability::KbdRgb => "Keyboard RGB Aura",
        Capability::FanCurves => "Custom fan curves",
        Capability::Telemetry => "Hardware sensors",
    }
}

pub fn format_redacted_diagnostics(
    version: &str,
    dmi: &DmiInfo,
    profile_str: Option<&str>,
    renderer_label: &str,
    caps: &BTreeMap<Capability, CapStatus>,
) -> String {
    let quirk = QuirkRegistry::embedded()
        .ok()
        .map(|reg| reg.match_dmi(dmi).id.clone())
        .unwrap_or_else(|| "generic".into());

    let mut lines = vec![
        format!("Asusius {version} (Pure-Rust GTK4 / libadwaita)"),
        format!(
            "Hardware: {} {} (Board: {}, BIOS: {})",
            dmi.sys_vendor, dmi.product_name, dmi.board_name, dmi.bios_version
        ),
        format!(
            "Quirk profile: {quirk} | Active profile: {} | Renderer: {renderer_label}",
            profile_str.unwrap_or("unknown")
        ),
    ];
    for c in Capability::ALL {
        if let Some(st) = caps.get(&c) {
            if st.available {
                lines.push(format!("  [ok] {}", cap_title(c)));
            } else {
                lines.push(format!(
                    "  [--] {}: {}",
                    cap_title(c),
                    if st.reason.is_empty() {
                        "unavailable"
                    } else {
                        &st.reason
                    }
                ));
            }
        }
    }
    let raw = lines.join("\n");
    let ctx = RedactContext {
        home: std::env::var("HOME").ok(),
        user: std::env::var("USER").ok(),
        hostname: std::env::var("HOSTNAME").ok(),
        serial_tokens: Vec::new(),
    };
    redact_hardware_report(&raw, &ctx)
}

pub struct AboutPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    quirk_row: adw::ActionRow,
    support_grp: adw::PreferencesGroup,
    support_rows: Vec<gtk4::Widget>,
    last_dmi: Rc<std::cell::RefCell<DmiInfo>>,
    last_caps: Rc<std::cell::RefCell<BTreeMap<Capability, CapStatus>>>,
    last_profile: Rc<std::cell::RefCell<Option<String>>>,
}

impl AboutPage {
    pub fn new(ctx: PageContext) -> Self {
        let last_dmi = Rc::new(std::cell::RefCell::new(DmiInfo::default()));
        let last_caps = Rc::new(std::cell::RefCell::new(BTreeMap::new()));
        let last_profile = Rc::new(std::cell::RefCell::new(None));

        let g_hero = adw::PreferencesGroup::new();
        let hero = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        hero.set_halign(gtk4::Align::Center);
        hero.set_margin_top(8);
        hero.set_margin_bottom(8);
        if let Some(tex) = app_icon_texture() {
            let img = gtk4::Image::from_paintable(Some(&tex));
            img.set_pixel_size(88);
            hero.append(&img);
        }
        let name = gtk4::Label::new(Some("Asusius"));
        name.add_css_class("about-name");
        let ver = gtk4::Label::new(Some(&format!("Version {}", env!("CARGO_PKG_VERSION"))));
        ver.add_css_class("about-version");
        let tag = gtk4::Label::new(Some(
            "Fans, power, graphics and lighting for ASUS TUF and ROG laptops.",
        ));
        tag.add_css_class("stat-sub");
        tag.set_wrap(true);
        hero.append(&name);
        hero.append(&ver);
        hero.append(&tag);
        g_hero.add(&hero);

        let quirk_row = adw::ActionRow::new();
        quirk_row.set_title(&esc("Hardware Identity & Quirk Match"));
        quirk_row.set_subtitle(&esc("Probing DMI & lean renderer…"));
        g_hero.add(&quirk_row);

        let support_grp = adw::PreferencesGroup::new();
        support_grp.set_title("Hardware Support");
        let copy_btn = action_button("Copy Diagnostics", "", Some("edit-copy-symbolic"));
        let dmi_c = Rc::clone(&last_dmi);
        let caps_c = Rc::clone(&last_caps);
        let prof_c = Rc::clone(&last_profile);
        let toast_c = Rc::clone(&ctx.toast);
        copy_btn.connect_clicked(move |_| {
            let text = format_redacted_diagnostics(
                env!("CARGO_PKG_VERSION"),
                &dmi_c.borrow(),
                prof_c.borrow().as_deref(),
                &renderer_summary(),
                &caps_c.borrow(),
            );
            if let Some(disp) = gtk4::gdk::Display::default() {
                disp.clipboard().set_text(&text);
                toast_c("Redacted diagnostics copied to clipboard");
            } else {
                toast_c("Clipboard unavailable");
            }
        });
        support_grp.set_header_suffix(Some(&copy_btn));

        let g_proj = adw::PreferencesGroup::new();
        g_proj.set_title("Project");
        for (title, sub, url) in [
            ("Source Repository", REPO_URL, Some(REPO_URL)),
            (
                "Report a Bug or Hardware Quirk",
                ISSUES_URL,
                Some(ISSUES_URL),
            ),
            ("License", "GPL-3.0-or-later · © Hamza Gouda", None),
        ] {
            let r = adw::ActionRow::new();
            r.set_title(title);
            r.set_subtitle(sub);
            if let Some(uri) = url {
                r.add_suffix(&gtk4::Image::from_icon_name("adw-external-link-symbolic"));
                r.set_activatable(true);
                let win_u = ctx.window.clone();
                let uri_s = uri.to_string();
                r.connect_activated(move |_| {
                    gtk4::UriLauncher::new(&uri_s).launch(
                        Some(&win_u),
                        gtk4::gio::Cancellable::NONE,
                        |_| {},
                    );
                });
            }
            g_proj.add(&r);
        }

        Self {
            root: prefs_scroll_page(&[&g_hero, &support_grp, &g_proj]),
            ctx,
            quirk_row,
            support_grp,
            support_rows: Vec::new(),
            last_dmi,
            last_caps,
            last_profile,
        }
    }
}

fn renderer_summary() -> String {
    let vk_dirs: Vec<&std::path::Path> = DEFAULT_VULKAN_ICD_DIRS
        .iter()
        .map(std::path::Path::new)
        .collect();
    let egl_dirs: Vec<&std::path::Path> = DEFAULT_EGL_VENDOR_DIRS
        .iter()
        .map(std::path::Path::new)
        .collect();
    let plan = resolve_renderer_plan(
        std::env::var("GSK_RENDERER").ok().as_deref(),
        std::env::var(RENDERER_ENV).ok().as_deref(),
        std::path::Path::new("/sys/class/drm"),
        &vk_dirs,
        &egl_dirs,
    );
    plan.active_label
}

impl PageWidget for AboutPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        self.ctx.hub.send(GuiCommand::FetchCapabilities);
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        *self.last_profile.borrow_mut() = status.profile.clone();
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::CapabilitiesLoaded { dmi, caps } = ev {
            *self.last_dmi.borrow_mut() = dmi.clone();
            *self.last_caps.borrow_mut() = caps.clone();

            let q_id = QuirkRegistry::embedded()
                .ok()
                .map(|r| r.match_dmi(dmi).id.clone())
                .unwrap_or_else(|| "generic".into());
            self.quirk_row.set_subtitle(&esc(&format!(
                "{} {} · Quirk: {q_id} · Renderer: {}",
                dmi.sys_vendor,
                dmi.product_name,
                renderer_summary()
            )));

            clear_pref_group_rows(&self.support_grp, &mut self.support_rows);
            for c in Capability::ALL {
                let st = caps.get(&c);
                let avail = st.is_some_and(|s| s.available);
                let r = adw::ActionRow::new();
                r.set_title(cap_title(c));
                if let Some(s) = st {
                    if !s.reason.is_empty() {
                        r.set_subtitle(&esc(&s.reason));
                    }
                }
                let p = pill_label("–", "dim");
                set_pill_tone(
                    &p,
                    if avail { "Available" } else { "Unavailable" },
                    if avail { "ok" } else { "dim" },
                );
                r.add_suffix(&p);
                let w: gtk4::Widget = r.upcast();
                self.support_grp.add(&w);
                self.support_rows.push(w);
            }
        }
    }
}
