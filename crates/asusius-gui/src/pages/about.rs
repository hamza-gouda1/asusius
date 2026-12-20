// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! About & Hardware Support Diagnostics page with real kernel hostname redaction,
//! rich system/GTK/Adw/capability diagnostics export, available-first sorted
//! capability rows with backend/fallback subtitles, and project links.

use std::collections::BTreeMap;
use std::rc::Rc;

use asusius_core::config::runtime_dir;
use asusius_core::models::{CapStatus, Capability};
use asusius_core::quirks::{DmiInfo, QuirkRegistry};
use asusius_core::sanitize::{redact_hardware_report, RedactContext};
use asusius_sys::sampler::{StaticSystemInfo, TelemetrySnapshot};
use gtk4::gio;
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
        return ("Simulated hardware", "");
    }
    match c {
        Capability::Profile => (
            "Direct sysfs",
            "platform_profile, throttle_thermal_policy, optional asusd/PPD",
        ),
        Capability::PowerLimits => ("Direct sysfs", "asus-armoury"),
        Capability::FirmwareAttributes => {
            ("Direct sysfs", "asus-armoury (optional asusd fallback)")
        }
        Capability::BatteryThreshold => (
            "Direct sysfs",
            "charge_control_end_threshold (optional asusd fallback)",
        ),
        Capability::BatteryHealth => ("Direct sysfs", "power_supply"),
        Capability::GpuMode => ("cardwire", "legacy supergfxd fallback / asus-armoury MUX"),
        Capability::KbdBrightness => (
            "Direct sysfs",
            "asus::kbd_backlight (optional asusd fallback)",
        ),
        Capability::KbdRgb => (
            "Direct sysfs (asusius-helper)",
            "TUF kbd_rgb_mode; optional asusd for ROG per-key",
        ),
        Capability::FanCurves => (
            "Direct sysfs (asusius-helper)",
            "asus_custom_fan_curve (optional asusd fallback)",
        ),
        Capability::Telemetry => ("procfs / sysfs / NVML", ""),
    }
}

fn is_fake_mode() -> bool {
    std::env::var_os("ASUSIUS_FAKE_WORLD").is_some()
        || std::env::var_os("ASUSIUS_FAKE_ROOT").is_some()
}

pub fn clean_laptop_model(dmi: &DmiInfo) -> String {
    let raw_vendor = dmi.sys_vendor.trim();
    let vendor = if raw_vendor.to_ascii_lowercase().starts_with("asustek") {
        "ASUS"
    } else {
        raw_vendor
    };
    let mut prod = dmi.product_name.trim().to_string();
    let board = dmi.board_name.trim();
    if !board.is_empty() {
        let under_board = format!("_{board}");
        if prod.ends_with(&under_board) {
            prod = prod[..prod.len() - under_board.len()].trim().to_string();
        }
        let space_board = format!(" {board}");
        if prod.ends_with(&space_board) && prod.len() > space_board.len() {
            prod = prod[..prod.len() - space_board.len()].trim().to_string();
        }
    }
    let model = if prod.is_empty() {
        vendor.to_string()
    } else if vendor.is_empty()
        || prod
            .to_ascii_lowercase()
            .starts_with(&vendor.to_ascii_lowercase())
    {
        prod
    } else {
        format!("{vendor} {prod}")
    };
    match (model.trim(), board) {
        ("", "") => "Unknown laptop".into(),
        ("", b) => b.to_string(),
        (m, "") => m.to_string(),
        (m, b) if m.eq_ignore_ascii_case(b) => m.to_string(),
        (m, b) => format!("{m} · {b}"),
    }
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

#[allow(clippy::too_many_arguments)]
pub fn format_snapshot_json(
    version: &str,
    dmi: &DmiInfo,
    static_info: Option<&StaticSystemInfo>,
    status: Option<&DaemonStatus>,
    tele: Option<&TelemetrySnapshot>,
    renderer_label: &str,
    fake_mode: bool,
    caps: &BTreeMap<Capability, CapStatus>,
) -> String {
    let quirk = QuirkRegistry::embedded()
        .ok()
        .map(|r| r.match_dmi(dmi).id.clone())
        .unwrap_or_else(|| "generic".into());
    let effective = normalize_caps_for_mode(caps, fake_mode);
    let mut cap_obj = serde_json::Map::new();
    for c in Capability::ALL {
        let st = effective
            .get(&c)
            .cloned()
            .unwrap_or_else(|| CapStatus::unavailable("unprobed"));
        let (backend, fallbacks) = cap_backends(c, fake_mode);
        cap_obj.insert(
            c.as_str().into(),
            serde_json::json!({
                "available": st.available,
                "backend": if st.available { Some(backend) } else { None },
                "fallbacks": fallbacks,
                "reason": st.reason,
            }),
        );
    }
    let raw = serde_json::to_string_pretty(&serde_json::json!({
        "asusius_version": version,
        "mode": if fake_mode { "fake" } else { "hardware" },
        "os": static_info.map(|s| s.os_name.clone()).unwrap_or_else(read_os_pretty_name),
        "kernel": static_info.map(|s| s.kernel.clone()).unwrap_or_else(read_kernel_release),
        "arch": std::env::consts::ARCH,
        "renderer": renderer_label,
        "dmi": {
            "sys_vendor": dmi.sys_vendor,
            "product_name": dmi.product_name,
            "board_name": dmi.board_name,
            "bios_version": dmi.bios_version,
            "matched_quirk": quirk,
        },
        "daemon": status,
        "telemetry_summary": tele.map(|t| serde_json::json!({
            "cpu_pct": t.cpu.total_pct,
            "cpu_temp_c": t.cpu.temp_c,
            "cpu_throttle_events": t.cpu.throttle_events,
            "mem_used_bytes": t.mem.used_bytes,
            "mem_total_bytes": t.mem.total_bytes,
            "dgpu_state": t.dgpu.runtime_status,
            "battery_pct": t.battery.percent,
        })),
        "capabilities": cap_obj,
    }))
    .unwrap_or_default();
    let ctx = RedactContext {
        home: std::env::var("HOME").ok(),
        user: std::env::var("USER").ok(),
        hostname: resolve_hostname(static_info.map(|s| s.hostname.as_str())),
        serial_tokens: Vec::new(),
    };
    redact_hardware_report(&raw, &ctx)
}

#[allow(clippy::too_many_arguments)]
pub fn format_snapshot_markdown(
    version: &str,
    dmi: &DmiInfo,
    static_info: Option<&StaticSystemInfo>,
    status: Option<&DaemonStatus>,
    tele: Option<&TelemetrySnapshot>,
    renderer_label: &str,
    fake_mode: bool,
    caps: &BTreeMap<Capability, CapStatus>,
) -> String {
    let diag = format_rich_diagnostics(
        version,
        dmi,
        static_info,
        status.and_then(|s| s.profile.as_deref()),
        renderer_label,
        None,
        fake_mode,
        caps,
    );
    let json_part = format_snapshot_json(
        version,
        dmi,
        static_info,
        status,
        tele,
        renderer_label,
        fake_mode,
        caps,
    );
    format!(
        "# Asusius System Snapshot (v{version})\n\n## Diagnostics\n\n```text\n{diag}\n```\n\n## Machine Summary\n\n```json\n{json_part}\n```\n"
    )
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
    tech_quirk_row: adw::ActionRow,
    tech_board_row: adw::ActionRow,
    tech_renderer_row: adw::ActionRow,
    tech_mode_row: adw::ActionRow,
    daemon_row: adw::ActionRow,
    support_grp: adw::PreferencesGroup,
    support_rows: Vec<gtk4::Widget>,
    last_dmi: Rc<std::cell::RefCell<DmiInfo>>,
    last_caps: Rc<std::cell::RefCell<Option<BTreeMap<Capability, CapStatus>>>>,
    last_profile: Rc<std::cell::RefCell<Option<String>>>,
    last_static: Rc<std::cell::RefCell<Option<StaticSystemInfo>>>,
    last_status: Rc<std::cell::RefCell<Option<DaemonStatus>>>,
    last_tele: Rc<std::cell::RefCell<Option<TelemetrySnapshot>>>,
}

impl AboutPage {
    pub fn new(ctx: PageContext) -> Self {
        let last_dmi = Rc::new(std::cell::RefCell::new(DmiInfo::default()));
        let last_caps = Rc::new(std::cell::RefCell::new(None));
        let last_profile = Rc::new(std::cell::RefCell::new(None));
        let last_static = Rc::new(std::cell::RefCell::new(None));
        let last_status = Rc::new(std::cell::RefCell::new(None));
        let last_tele = Rc::new(std::cell::RefCell::new(None));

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

        let g_ident = adw::PreferencesGroup::new();
        let quirk_row = adw::ActionRow::new();
        quirk_row.set_title(&esc("Laptop model"));
        quirk_row.set_subtitle(&esc("Detecting laptop model…"));
        quirk_row.set_subtitle_lines(0);
        g_ident.add(&quirk_row);

        let daemon_row = adw::ActionRow::new();
        daemon_row.set_title(&esc("Background service (asusiusd)"));
        daemon_row.set_subtitle(&esc("Checking background service…"));
        daemon_row.set_subtitle_lines(0);
        g_ident.add(&daemon_row);

        let tech_exp = adw::ExpanderRow::new();
        tech_exp.set_title("Technical details");
        tech_exp.set_subtitle("Quirk match, board BIOS, renderer, and runtime mode");
        tech_exp.set_expanded(false);

        let make_tech_row = |title: &str, init: &str| {
            let row = adw::ActionRow::new();
            row.set_title(&esc(title));
            row.set_subtitle(&esc(init));
            row.set_subtitle_lines(0);
            tech_exp.add_row(&row);
            row
        };
        let tech_quirk_row = make_tech_row("Matched quirk", "Pending…");
        let tech_board_row = make_tech_row("Board & BIOS", "Pending…");
        let tech_renderer_row = make_tech_row("Graphics renderer", &renderer_summary());
        let tech_mode_row = make_tech_row(
            "Runtime mode",
            if is_fake_mode() {
                "Demo mode · Simulated hardware"
            } else {
                "Hardware"
            },
        );
        g_ident.add(&tech_exp);

        let support_grp = adw::PreferencesGroup::new();
        support_grp.set_title("Hardware support");
        support_grp.set_description(Some(
            "Features exposed by this laptop and which backend manages each.",
        ));
        wrap_group_title(&support_grp);

        let g_snap = adw::PreferencesGroup::new();
        g_snap.set_title(&esc("Diagnostics & Support"));
        g_snap.set_description(Some(
            "Re-probe hardware, copy plain-text diagnostics, or export an anonymized report.",
        ));
        wrap_group_title(&g_snap);

        let refresh_caps_row = adw::ActionRow::new();
        refresh_caps_row.set_title(&esc("Hardware capabilities"));
        refresh_caps_row.set_subtitle(&esc(
            "Re-checks firmware, sysfs, D-Bus services, and sensors",
        ));
        let refresh_caps_btn = action_button("Re-probe", "flat", Some("view-refresh-symbolic"));
        let hub_rc = Rc::clone(&ctx.hub);
        refresh_caps_btn.connect_clicked(move |_| hub_rc.send(GuiCommand::FetchCapabilities));
        refresh_caps_row.add_suffix(&refresh_caps_btn);
        g_snap.add(&refresh_caps_row);

        let copy_row = adw::ActionRow::new();
        copy_row.set_title(&esc("Copy plain-text diagnostics"));
        copy_row.set_subtitle(&esc(
            "Includes versions, hardware quirk, and sensor support for bug reports",
        ));
        copy_row.set_subtitle_lines(0);
        let copy_btn = action_button("Copy Diagnostics", "flat", Some("edit-copy-symbolic"));
        copy_row.add_suffix(&copy_btn);
        g_snap.add(&copy_row);

        let export_row = adw::ActionRow::new();
        export_row.set_title(&esc("Export redacted snapshot"));
        export_row.set_subtitle(&esc(
            "Automatically strips hostname, username, home path, IPs, MACs, and serials",
        ));
        export_row.set_subtitle_lines(0);
        let export_menu = gio::Menu::new();
        export_menu.append(Some("Export as JSON…"), Some("about.export-json"));
        export_menu.append(Some("Export as Markdown…"), Some("about.export-md"));
        let export_btn = adw::SplitButton::new();
        let export_inner = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        export_inner.append(&gtk4::Image::from_icon_name("document-save-symbolic"));
        export_inner.append(&gtk4::Label::new(Some("Export")));
        export_btn.set_child(Some(&export_inner));
        export_btn.set_menu_model(Some(&export_menu));
        export_btn.set_valign(gtk4::Align::Center);
        export_btn.set_tooltip_text(Some(
            "Save a redacted system snapshot (JSON by default, or Markdown from menu)",
        ));
        export_row.add_suffix(&export_btn);
        g_snap.add(&export_row);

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

        let export_snapshot = {
            let dmi_w = Rc::downgrade(&last_dmi);
            let caps_w = Rc::downgrade(&last_caps);
            let stat_w = Rc::downgrade(&last_static);
            let st_w = Rc::downgrade(&last_status);
            let tele_w = Rc::downgrade(&last_tele);
            let win_w = ctx.window.downgrade();
            let toast_w = Rc::clone(&ctx.toast);
            Rc::new(move |is_md: bool| {
                let (Some(d_r), Some(c_r), Some(si_r), Some(st_r), Some(te_r), Some(win)) = (
                    dmi_w.upgrade(),
                    caps_w.upgrade(),
                    stat_w.upgrade(),
                    st_w.upgrade(),
                    tele_w.upgrade(),
                    win_w.upgrade(),
                ) else {
                    return;
                };
                let dmi = d_r.borrow().clone();
                let caps = c_r.borrow().clone().unwrap_or_default();
                let st_info = si_r.borrow().clone();
                let status = st_r.borrow().clone();
                let tele = te_r.borrow().clone();
                let content = if is_md {
                    format_snapshot_markdown(
                        env!("CARGO_PKG_VERSION"),
                        &dmi,
                        st_info.as_ref(),
                        status.as_ref(),
                        tele.as_ref(),
                        &renderer_summary(),
                        is_fake_mode(),
                        &caps,
                    )
                } else {
                    format_snapshot_json(
                        env!("CARGO_PKG_VERSION"),
                        &dmi,
                        st_info.as_ref(),
                        status.as_ref(),
                        tele.as_ref(),
                        &renderer_summary(),
                        is_fake_mode(),
                        &caps,
                    )
                };
                let ext = if is_md { "md" } else { "json" };
                let fd = gtk4::FileDialog::builder()
                    .title("Export Redacted System Snapshot")
                    .initial_name(format!("asusius-snapshot.{ext}"))
                    .build();
                let t_cb = Rc::clone(&toast_w);
                fd.save(Some(&win), gio::Cancellable::NONE, move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            match std::fs::write(&path, &content) {
                                Ok(()) => t_cb(&format!("Snapshot exported to {}", path.display())),
                                Err(e) => t_cb(&format!("Snapshot export failed: {e}")),
                            }
                        }
                    }
                });
            })
        };

        let exp_click = Rc::clone(&export_snapshot);
        export_btn.connect_clicked(move |_| exp_click(false));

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

        let root = prefs_scroll_page(&[&g_hero, &g_ident, &g_snap, &support_grp, &g_proj]);
        let about_actions = gio::SimpleActionGroup::new();
        let exp_json_fn = Rc::clone(&export_snapshot);
        let a_json = gio::SimpleAction::new("export-json", None);
        a_json.connect_activate(move |_, _| exp_json_fn(false));
        let exp_md_fn = Rc::clone(&export_snapshot);
        let a_md = gio::SimpleAction::new("export-md", None);
        a_md.connect_activate(move |_, _| exp_md_fn(true));
        about_actions.add_action(&a_json);
        about_actions.add_action(&a_md);
        root.insert_action_group("about", Some(&about_actions));

        let mut page = Self {
            root,
            ctx,
            quirk_row,
            tech_quirk_row,
            tech_board_row,
            tech_renderer_row,
            tech_mode_row,
            daemon_row,
            support_grp,
            support_rows: Vec::new(),
            last_dmi,
            last_caps,
            last_profile,
            last_static,
            last_status,
            last_tele,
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

fn read_proc_rss_mib(pid: u32) -> Option<f64> {
    if pid == 0 {
        return None;
    }
    let raw = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: f64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb / 1024.0);
        }
    }
    None
}

fn format_daemon_status_row(status: &DaemonStatus) -> (String, Option<String>) {
    if status.running {
        let mut parts = vec![format!("Running (PID {})", status.pid)];
        if let Some(mib) = read_proc_rss_mib(status.pid) {
            parts.push(format!("{mib:.1} MiB RAM"));
        }
        parts.push(format!("{} active rule(s)", status.active_rules.len()));
        let eff = status.effects.effect.as_deref().unwrap_or("off");
        parts.push(format!("effects: {eff}"));
        let tip = if status.no_new_privs {
            "Background service asusiusd handles automation and lighting (running sandboxed without privilege escalation)".to_string()
        } else {
            "Background service asusiusd handles automation and lighting".to_string()
        };
        (parts.join(" · "), Some(tip))
    } else {
        (
            "Stopped (background automation and keyboard effects paused)".to_string(),
            None,
        )
    }
}

impl PageWidget for AboutPage {
    fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn on_shown(&mut self) {
        if self.last_status.borrow().is_none() {
            let status_path = runtime_dir().join("status.json");
            let loaded = std::fs::read_to_string(&status_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<DaemonStatus>(&raw).ok());
            if let Some(st) = loaded {
                self.on_daemon_status(&st);
            } else {
                self.daemon_row.set_subtitle(&esc(
                    "Stopped (background automation and keyboard effects paused)",
                ));
            }
        }
        self.ctx.hub.send(GuiCommand::FetchCapabilities);
    }

    fn on_refresh(&mut self) {
        self.on_shown();
    }

    fn on_static_info(&mut self, info: &StaticSystemInfo) {
        *self.last_static.borrow_mut() = Some(info.clone());
    }

    fn on_telemetry(&mut self, snap: &TelemetrySnapshot, _temp_unit: &str) {
        *self.last_tele.borrow_mut() = Some(snap.clone());
    }

    fn on_daemon_status(&mut self, status: &DaemonStatus) {
        *self.last_profile.borrow_mut() = status.profile.clone();
        *self.last_status.borrow_mut() = Some(status.clone());
        let (txt, tip) = format_daemon_status_row(status);
        self.daemon_row.set_subtitle(&esc(&txt));
        self.daemon_row.set_tooltip_text(tip.as_deref());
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
            self.quirk_row.set_subtitle(&esc(&clean_laptop_model(dmi)));
            self.tech_quirk_row.set_subtitle(&esc(&q_id));
            let board_bios = match (dmi.board_name.trim(), dmi.bios_version.trim()) {
                ("", "") => "–".to_string(),
                (b, "") => b.to_string(),
                ("", bios) => format!("BIOS {bios}"),
                (b, bios) => format!("{b} · BIOS {bios}"),
            };
            self.tech_board_row.set_subtitle(&esc(&board_bios));
            self.tech_renderer_row
                .set_subtitle(&esc(&renderer_summary()));
            self.tech_mode_row.set_subtitle(&esc(if fake_mode {
                "Demo mode · Simulated hardware"
            } else {
                "Hardware"
            }));

            clear_pref_group_rows(&self.support_grp, &mut self.support_rows);

            let total_count = effective_caps.len();
            let avail_count = effective_caps.values().filter(|s| s.available).count();
            self.support_grp.set_description(Some(&format!(
                "{avail_count} of {total_count} hardware capabilities available on this laptop."
            )));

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
                    let sub = format!("Managed by {backend}");
                    let tip = (!fallbacks.is_empty()).then(|| format!("Fallback: {fallbacks}"));
                    (sub, pill_label("Available", "accent"), tip)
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

#[cfg(test)]
mod tests {
    use super::clean_laptop_model;
    use asusius_core::quirks::DmiInfo;

    #[test]
    fn clean_laptop_model_normalizes_vendor_and_board() {
        let fx = DmiInfo {
            sys_vendor: "ASUSTeK COMPUTER INC.".into(),
            product_name: "ASUS TUF Gaming F16 FX608JHR_FX608JHR".into(),
            board_name: "FX608JHR".into(),
            ..DmiInfo::default()
        };
        assert_eq!(clean_laptop_model(&fx), "ASUS TUF Gaming F16 · FX608JHR");

        let clean = DmiInfo {
            sys_vendor: "ASUSTeK COMPUTER INC.".into(),
            product_name: "ROG Zephyrus G14".into(),
            board_name: "GA403UI".into(),
            ..DmiInfo::default()
        };
        assert_eq!(
            clean_laptop_model(&clean),
            "ASUS ROG Zephyrus G14 · GA403UI"
        );

        let empty = DmiInfo::default();
        assert_eq!(clean_laptop_model(&empty), "Unknown laptop");
    }
}
