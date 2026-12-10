// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! About & Hardware Support Diagnostics page with real kernel hostname redaction,
//! rich system/GTK/Adw/capability diagnostics export, available-first sorted
//! capability rows with backend/fallback subtitles, and project links.

use std::collections::BTreeMap;
use std::rc::Rc;

use asusius_core::models::{CapStatus, Capability};
use asusius_core::quirks::{DmiInfo, QuirkRegistry};
use asusius_core::sanitize::{redact_hardware_report, RedactContext};
use asusius_sys::sampler::StaticSystemInfo;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::lean::{
    resolve_renderer_plan, DEFAULT_EGL_VENDOR_DIRS, DEFAULT_VULKAN_ICD_DIRS, RENDERER_ENV,
};
use crate::pages::{
    action_button, clear_pref_group_rows, esc, pill_label, prefs_scroll_page, wrap_group_title,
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
        Capability::BatteryThreshold => "Charge limit",
        Capability::BatteryHealth => "Battery health",
        Capability::GpuMode => "GPU mode",
        Capability::KbdBrightness => "Keyboard brightness",
        Capability::KbdRgb => "Keyboard effects",
        Capability::FanCurves => "Fan curves",
        Capability::Telemetry => "Sensors",
    }
}

fn cap_backends(c: Capability, fake_world: bool) -> (&'static str, &'static str) {
    if fake_world {
        return ("fake world", "");
    }
    match c {
        Capability::Profile => ("asusd / platform_profile", "power-profiles-daemon, sysfs"),
        Capability::PowerLimits => ("asus-armoury", "sysfs"),
        Capability::FirmwareAttributes => ("asus-armoury", "asusd D-Bus"),
        Capability::BatteryThreshold => ("asusd / sysfs", "charge_control_end_threshold"),
        Capability::BatteryHealth => ("sysfs power_supply", ""),
        Capability::GpuMode => ("supergfxd", ""),
        Capability::KbdBrightness => ("asusd / sysfs leds", "asus::kbd_backlight"),
        Capability::KbdRgb => ("asusd Aura", ""),
        Capability::FanCurves => ("asusd / hwmon", "asus_custom_fan_curve"),
        Capability::Telemetry => ("procfs / sysfs / NVML", ""),
    }
}

fn is_fake_mode() -> bool {
    std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
        || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some()
}

pub fn resolve_hostname(static_hostname: Option<&str>) -> Option<String> {
    if let Some(h) = static_hostname.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(h.to_string());
    }
    if let Ok(raw) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_kernel_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn read_os_pretty_name() -> String {
    if let Ok(txt) = std::fs::read_to_string("/etc/os-release") {
        for line in txt.lines() {
            if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                let cleaned = rest.trim().trim_matches('"').trim_matches('\'');
                if !cleaned.is_empty() {
                    return cleaned.to_string();
                }
            }
        }
    }
    std::env::consts::OS.to_string()
}

pub fn format_redacted_diagnostics(
    version: &str,
    dmi: &DmiInfo,
    profile_str: Option<&str>,
    renderer_label: &str,
    caps: &BTreeMap<Capability, CapStatus>,
) -> String {
    format_rich_diagnostics(
        version,
        dmi,
        None,
        profile_str,
        renderer_label,
        None,
        is_fake_mode(),
        caps,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn format_rich_diagnostics(
    version: &str,
    dmi: &DmiInfo,
    static_info: Option<&StaticSystemInfo>,
    profile_str: Option<&str>,
    renderer_label: &str,
    toolkit_versions: Option<(u32, u32, u32, u32, u32, u32)>,
    fake_mode: bool,
    caps: &BTreeMap<Capability, CapStatus>,
) -> String {
    let quirk = QuirkRegistry::embedded()
        .ok()
        .map(|reg| reg.match_dmi(dmi).id.clone())
        .unwrap_or_else(|| "generic".into());

    let os_name = static_info
        .map(|s| s.os_name.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(read_os_pretty_name);
    let kernel = static_info
        .map(|s| s.kernel.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(read_kernel_release);
    let arch = std::env::consts::ARCH;

    let mut lines = vec![
        format!("Asusius {version}"),
        format!("System: {os_name} | Kernel: {kernel} ({arch})"),
    ];
    if let Some((gmaj, gmin, gmic, amaj, amin, amic)) = toolkit_versions {
        lines.push(format!(
            "GTK {gmaj}.{gmin}.{gmic} | Adw {amaj}.{amin}.{amic} | Renderer: {renderer_label}"
        ));
    } else {
        lines.push(format!("Renderer: {renderer_label}"));
    }
    lines.push(format!(
        "Hardware: {} {} (Board: {}, BIOS: {}, Quirk: {quirk})",
        dmi.sys_vendor, dmi.product_name, dmi.board_name, dmi.bios_version
    ));
    lines.push(format!(
        "Mode: {} | Active profile: {}",
        if fake_mode { "fake" } else { "hardware" },
        profile_str.unwrap_or("unknown")
    ));

    let effective_caps = normalize_caps_for_mode(caps, fake_mode);
    for c in Capability::ALL {
        if let Some(st) = effective_caps.get(&c) {
            if st.available {
                let (backend, _) = cap_backends(c, fake_mode);
                lines.push(format!("  [ok] {}: {backend}", cap_title(c)));
            } else {
                lines.push(format!(
                    "  [--] {}: {}",
                    cap_title(c),
                    if st.reason.is_empty() {
                        "unsupported"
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
        hostname: resolve_hostname(static_info.map(|s| s.hostname.as_str())),
        serial_tokens: Vec::new(),
    };
    redact_hardware_report(&raw, &ctx)
}

fn normalize_caps_for_mode(
    caps: &BTreeMap<Capability, CapStatus>,
    fake_mode: bool,
) -> BTreeMap<Capability, CapStatus> {
    let mut out = caps.clone();
    if fake_mode && std::env::var_os("ASUSIUS_FAKE_WORLD").is_some() {
        out.entry(Capability::BatteryHealth)
            .or_insert_with(CapStatus::ok);
        out.entry(Capability::Telemetry)
            .or_insert_with(CapStatus::ok);
        out.entry(Capability::PowerLimits)
            .or_insert_with(|| CapStatus::unavailable("Simulated world (no asus-armoury limits)"));
    }
    out
}

pub struct AboutPage {
    root: adw::PreferencesPage,
    ctx: PageContext,
    quirk_row: adw::ActionRow,
    support_grp: adw::PreferencesGroup,
    support_rows: Vec<gtk4::Widget>,
    last_dmi: Rc<std::cell::RefCell<DmiInfo>>,
    last_caps: Rc<std::cell::RefCell<Option<BTreeMap<Capability, CapStatus>>>>,
    last_profile: Rc<std::cell::RefCell<Option<String>>>,
    last_static: Rc<std::cell::RefCell<Option<StaticSystemInfo>>>,
}

impl AboutPage {
    pub fn new(ctx: PageContext) -> Self {
        let last_dmi = Rc::new(std::cell::RefCell::new(DmiInfo::default()));
        let last_caps = Rc::new(std::cell::RefCell::new(None));
        let last_profile = Rc::new(std::cell::RefCell::new(None));
        let last_static = Rc::new(std::cell::RefCell::new(None));

        let g_hero = adw::PreferencesGroup::new();
        let hero = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        hero.set_halign(gtk4::Align::Center);
        hero.set_margin_top(8);
        hero.set_margin_bottom(8);
        if let Some(tex) = app_icon_texture() {
            let img = gtk4::Image::from_paintable(Some(&tex));
            img.set_pixel_size(96);
            img.set_margin_bottom(10);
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
        tag.set_margin_top(6);
        hero.append(&name);
        hero.append(&ver);
        hero.append(&tag);
        g_hero.add(&hero);

        let quirk_row = adw::ActionRow::new();
        quirk_row.set_title(&esc("Hardware identity & quirk match"));
        quirk_row.set_subtitle(&esc("Probing DMI & renderer…"));
        quirk_row.set_subtitle_lines(0);
        g_hero.add(&quirk_row);

        let support_grp = adw::PreferencesGroup::new();
        support_grp.set_title("Hardware support");
        support_grp.set_description(Some(
            "What this system exposes and which backend handles it.",
        ));
        wrap_group_title(&support_grp);

        let copy_btn = action_button("Copy diagnostics", "flat", Some("edit-copy-symbolic"));
        copy_btn.set_valign(gtk4::Align::Center);
        let dmi_c = Rc::downgrade(&last_dmi);
        let caps_c = Rc::downgrade(&last_caps);
        let prof_c = Rc::downgrade(&last_profile);
        let static_c = Rc::downgrade(&last_static);
        let toast_c = Rc::clone(&ctx.toast);
        copy_btn.connect_clicked(move |_| {
            let (Some(dmi_r), Some(caps_r), Some(prof_r), Some(stat_r)) = (
                dmi_c.upgrade(),
                caps_c.upgrade(),
                prof_c.upgrade(),
                static_c.upgrade(),
            ) else {
                return;
            };
            let dmi = dmi_r.borrow().clone();
            let caps = caps_r.borrow().clone().unwrap_or_default();
            let prof = prof_r.borrow().clone();
            let st_info = stat_r.borrow().clone();
            let text = format_rich_diagnostics(
                env!("CARGO_PKG_VERSION"),
                &dmi,
                st_info.as_ref(),
                prof.as_deref(),
                &renderer_summary(),
                Some((
                    gtk4::major_version(),
                    gtk4::minor_version(),
                    gtk4::micro_version(),
                    adw::major_version(),
                    adw::minor_version(),
                    adw::micro_version(),
                )),
                is_fake_mode(),
                &caps,
            );
            if let Some(disp) = gtk4::gdk::Display::default() {
                disp.clipboard().set_text(&text);
                toast_c("Diagnostics copied to clipboard");
            } else {
                toast_c("Could not access clipboard");
            }
        });
        support_grp.set_header_suffix(Some(&copy_btn));

        let g_proj = adw::PreferencesGroup::new();
        g_proj.set_title("Project");
        for (title, sub, url) in [
            ("Source repository", REPO_URL, Some(REPO_URL)),
            (
                "Report a bug or hardware quirk",
                ISSUES_URL,
                Some(ISSUES_URL),
            ),
            ("License", "GPL-3.0-or-later · © Hamza Gouda", None),
        ] {
            let r = adw::ActionRow::new();
            r.set_title(&esc(title));
            r.set_subtitle(&esc(sub));
            if let Some(uri) = url {
                r.add_suffix(&gtk4::Image::from_icon_name("adw-external-link-symbolic"));
                r.set_activatable(true);
                let win_w = ctx.window.downgrade();
                let toast_w = Rc::clone(&ctx.toast);
                let uri_s = uri.to_string();
                r.connect_activated(move |_| {
                    let win_opt = win_w.upgrade();
                    let launcher = gtk4::UriLauncher::new(&uri_s);
                    let uri_fallback = uri_s.clone();
                    let t_cb = Rc::clone(&toast_w);
                    launcher.launch(win_opt.as_ref(), gtk4::gio::Cancellable::NONE, move |res| {
                        if res.is_err() {
                            t_cb(&format!("Open: {uri_fallback}"));
                        }
                    });
                });
            }
            g_proj.add(&r);
        }

        let mut page = Self {
            root: prefs_scroll_page(&[&g_hero, &support_grp, &g_proj]),
            ctx,
            quirk_row,
            support_grp,
            support_rows: Vec::new(),
            last_dmi,
            last_caps,
            last_profile,
            last_static,
        };
        page.render_loading_row();
        page
    }

    fn render_loading_row(&mut self) {
        clear_pref_group_rows(&self.support_grp, &mut self.support_rows);
        let row = adw::ActionRow::new();
        row.set_title(&esc("Checking hardware support…"));
        row.set_subtitle(&esc("Reading firmware, D-Bus, and sensor capabilities."));
        let w: gtk4::Widget = row.upcast();
        self.support_grp.add(&w);
        self.support_rows.push(w);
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

    fn on_refresh(&mut self) {
        self.on_shown();
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        *self.last_static.borrow_mut() = Some(info.clone());
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        *self.last_profile.borrow_mut() = status.profile.clone();
    }

    fn on_event(&mut self, ev: &GuiEvent) {
        if let GuiEvent::CapabilitiesLoaded { dmi, caps } = ev {
            let fake_mode = is_fake_mode();
            let effective_caps = normalize_caps_for_mode(caps, fake_mode);
            *self.last_dmi.borrow_mut() = dmi.clone();
            *self.last_caps.borrow_mut() = Some(effective_caps.clone());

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

            let mut ordered: Vec<Capability> = effective_caps.keys().copied().collect();
            ordered.sort_by_key(|c| {
                let avail = effective_caps.get(c).is_some_and(|s| s.available);
                (!avail, cap_title(*c))
            });

            for c in ordered {
                let Some(st) = effective_caps.get(&c) else {
                    continue;
                };
                let title = cap_title(c);
                let (sub, badge, tooltip) = if st.available {
                    let (backend, fallbacks) = cap_backends(c, fake_mode);
                    let sub = if fallbacks.is_empty() {
                        format!("Handled by {backend}")
                    } else {
                        format!("Handled by {backend} · fallback {fallbacks}")
                    };
                    (sub, pill_label("Available", "accent"), None)
                } else {
                    let reason = st.reason.trim();
                    let sub = if reason.is_empty() {
                        "Not provided by firmware or driver on this laptop.".to_string()
                    } else {
                        format!("Unavailable — {reason}")
                    };
                    let tip = if reason.is_empty() {
                        None
                    } else {
                        Some(reason.to_string())
                    };
                    (sub, pill_label("Unavailable", "dim"), tip)
                };

                let r = adw::ActionRow::new();
                r.set_title(&esc(title));
                r.set_subtitle(&esc(&sub));
                r.set_subtitle_lines(0);
                if let Some(tip) = tooltip {
                    r.set_tooltip_text(Some(&tip));
                }
                r.add_suffix(&badge);
                let w: gtk4::Widget = r.upcast();
                self.support_grp.add(&w);
                self.support_rows.push(w);
            }
        }
    }
}
