// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]
#![deny(clippy::all)]

//! Gate A zero-stub / zero-dead-CSS parity gate tests plus Cycle 2 GUI
//! viewmodel, command palette, updates manifest, power budget, automation,
//! agent access, palette WCAG contrast, app-key resolution, and snapshot tests.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use asusius_core::automation::{
    format_hhmm, normalize_hex_rgb, parse_hhmm, parse_rules_from_values, slugify_rule_id,
};
use asusius_core::config::AppConfig;
use asusius_core::mcp::{AccessLevel, ToolTier};
use asusius_core::models::{CapStatus, Capability, FanCurve, SourceResult, UpdateItem};
use asusius_core::quirks::DmiInfo;
use asusius_gui::app_info::AppResolver;
use asusius_gui::pages::about::{format_snapshot_json, format_snapshot_markdown, resolve_hostname};
use asusius_gui::pages::battery::compute_power_budget;
use asusius_gui::pages::updates::{filter_items_security, format_update_manifest_json};
use asusius_gui::palette::{hex_to_rgb, wcag_contrast_ratio, ChartPalette};
use asusius_gui::shell::{all_palette_entries, filter_palette_entries, PaletteKind};
use asusius_gui::viewmodels::{find_nav_entry, gpu_vendor_title, NAV_ENTRIES};
use asusius_sys::sampler::{StaticSystemInfo, TelemetrySnapshot};
use asusius_sys::updates_runner::UpdatesReport;
use proptest::prelude::*;
use serde_json::json;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn production_code(path: &Path) -> String {
    let raw = fs::read_to_string(path).expect("readable source file");
    raw.split("#[cfg(test)]").next().unwrap_or(&raw).to_string()
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                collect_rs_files(&p, out);
            } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(p);
            }
        }
    }
}

fn mk_item(id: &str, name: &str, security: bool) -> UpdateItem {
    UpdateItem {
        id: id.into(),
        source: "apt".into(),
        name: name.into(),
        current: Some("1.0".into()),
        available: Some("1.1".into()),
        size: Some(4096),
        security,
        description: String::new(),
        needs_reboot: false,
        apply_method: "packagekit".into(),
        kind: "package".into(),
        extra: BTreeMap::new(),
    }
}

#[test]
fn gate_a_no_stubbed_updates_runner_strings() {
    let root = repo_root();
    let txt = production_code(&root.join("crates/asusius-sys/src/updates_runner.rs"));
    assert!(
        !txt.contains("deferred to helper"),
        "updates_runner.rs must execute real updates, not defer stub"
    );
    assert!(
        !txt.contains("Synthetic changelog"),
        "updates_runner.rs must never synthesize fake changelogs"
    );
}

#[test]
fn gate_a_no_noop_nvml_outside_gui_isolation() {
    let root = repo_root();
    for rel in [
        "crates/asusiusd/src/lib.rs",
        "crates/asusiusd/src/analytics_sampler.rs",
        "crates/asusius-cli/src/lib.rs",
    ] {
        let txt = production_code(&root.join(rel));
        assert!(
            !txt.contains("NoopNvml"),
            "{rel} must not hardcode NoopNvml in production"
        );
    }
    let rt = production_code(&root.join("crates/asusius-gui/src/runtime.rs"));
    assert!(
        !rt.contains("detect_dgpu_culprits_with(&ctx.sysfs, &NoopNvml)"),
        "FetchDgpuCulprits must use daemon IPC/real NVML instead of NoopNvml"
    );
}

#[test]
fn gate_a_no_fire_and_forget_mutating_dbus() {
    let root = repo_root();
    for rel in [
        "crates/asusius-sys/src/services.rs",
        "crates/asusius-sys/src/display.rs",
        "crates/asusius-sys/src/dbus.rs",
    ] {
        let txt = production_code(&root.join(rel));
        assert!(
            !txt.contains("call_noreply"),
            "{rel} must await mutating D-Bus replies instead of call_noreply"
        );
    }
}

#[test]
fn gate_a_automation_engine_active_and_canonical_schema() {
    let root = repo_root();
    let daemon_src = production_code(&root.join("crates/asusiusd/src/lib.rs"));
    assert!(
        daemon_src.contains("AutomationEngine") && daemon_src.contains("active_rules"),
        "asusiusd must evaluate cfg.automation.rules via AutomationEngine"
    );
    let page = production_code(&root.join("crates/asusius-gui/src/pages/automation.rs"));
    for legacy in ["\"ac_online\"", "\"on_battery\"", "\"time_window\""] {
        assert!(
            !page.contains(legacy),
            "pages/automation.rs must not emit legacy schema key {legacy}"
        );
    }
}

#[test]
fn gate_a_agent_audit_log_and_overdrive_and_fancurve_and_app_info() {
    let root = repo_root();
    let mcp_srv = production_code(&root.join("crates/asusius-cli/src/mcp_server.rs"));
    let agent_page = production_code(&root.join("crates/asusius-gui/src/pages/agent.rs"));
    assert!(mcp_srv.contains("agent-audit.log"));
    assert!(agent_page.contains("agent-audit.log"));
    assert!(!agent_page.contains("agent-audit.jsonl"));

    let disp_page = production_code(&root.join("crates/asusius-gui/src/pages/display.rs"));
    let rt = production_code(&root.join("crates/asusius-gui/src/runtime.rs"));
    assert!(rt.contains("\"panel_overdrive\""));
    assert!(!disp_page.contains("\"panel_od\""));
    assert!(!rt.contains("\"panel_od\""));

    let fans_page = production_code(&root.join("crates/asusius-gui/src/pages/fans.rs"));
    assert!(!fans_page.contains("FanCurveCanvas::new(|_| {})"));
    assert!(fans_page.contains("to_ascii_uppercase"));

    let procs_page = production_code(&root.join("crates/asusius-gui/src/pages/processes.rs"));
    let mem_page = production_code(&root.join("crates/asusius-gui/src/pages/memory.rs"));
    assert!(procs_page.contains("app_resolver"));
    assert!(mem_page.contains("app_resolver"));
}

macro_rules! css_class_wired_matrix {
    ($($fn_name:ident => $class:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let root = repo_root();
                let mut files = Vec::new();
                collect_rs_files(&root.join("crates/asusius-gui/src"), &mut files);
                let needle = format!("\"{}\"", $class);
                let found = files.iter().any(|f| production_code(f).contains(&needle));
                assert!(found, "CSS class .{} has zero attachment sites in asusius-gui/src", $class);
            }
        )+
    };
}

css_class_wired_matrix! {
    css_main_headerbar => "main-headerbar",
    css_content_area => "content-area",
    css_sidebar_brand => "sidebar-brand",
    css_brand_title => "brand-title",
    css_tile => "tile",
    css_tile_title => "tile-title",
    css_profile_chip => "profile-chip",
    css_power_indicator => "power-indicator",
    css_nav_badge => "nav-badge",
    css_proc_table => "proc-table",
    css_svc_state => "svc-state",
    css_svc_details => "svc-details",
    css_metric_card => "metric-card",
    css_quick_pill => "quick-pill",
    css_setup_card => "setup-card",
    css_stat_cell => "stat-cell",
    css_monitor_note => "monitor-note",
    css_disk_crumbs => "disk-crumbs",
    css_disk_map_row => "disk-map-row",
    css_chart_legend => "chart-legend",
}

#[test]
fn command_palette_includes_all_21_pages_and_16_actions() {
    let entries = all_palette_entries();
    let page_n = entries
        .iter()
        .filter(|e| matches!(e.kind, PaletteKind::Page(_)))
        .count();
    let act_n = entries
        .iter()
        .filter(|e| matches!(e.kind, PaletteKind::Action(_)))
        .count();
    assert_eq!(page_n, NAV_ENTRIES.len());
    assert_eq!(act_n, 16);
    let unique: BTreeSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(unique.len(), entries.len());
}

macro_rules! palette_query_matrix {
    ($($fn_name:ident => ($q:expr, $expected_id:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let all = all_palette_entries();
                let hits = filter_palette_entries(&all, $q);
                assert!(
                    hits.iter().any(|e| e.id == $expected_id),
                    "query '{}' did not match '{}'",
                    $q,
                    $expected_id
                );
            }
        )+
    };
}

palette_query_matrix! {
    pal_quiet => ("quiet", "action:profile:quiet"),
    pal_balanced => ("balanced", "action:profile:balanced"),
    pal_perf => ("performance", "action:profile:performance"),
    pal_ch80 => ("charge 80", "action:charge:80"),
    pal_ch100 => ("charge 100", "action:charge:100"),
    pal_upd => ("check updates", "action:updates:check"),
    pal_culp => ("culprits", "action:dgpu:culprits"),
    pal_copy => ("copy diagnostics", "action:about:copy"),
    pal_gm_on => ("enable smart game", "action:gamemode:on"),
    pal_gm_off => ("disable smart game", "action:gamemode:off"),
    pal_wf_quiet => ("quiet study", "action:scenario:quiet-study"),
    pal_wf_bal => ("daily workflow", "action:scenario:balanced"),
    pal_wf_dock => ("docked max", "action:scenario:docked-max"),
    pal_scen => ("restore", "action:scenario:restore"),
    pal_temp => ("fahrenheit", "action:prefs:temp"),
    pal_theme => ("bordeaux", "action:prefs:theme"),
    pal_cpu => ("processor", "page:cpu"),
    pal_mem => ("memory", "page:memory"),
    pal_fans => ("fan curves", "page:fans"),
    pal_kbd => ("keyboard", "page:keyboard"),
    pal_agent => ("agent", "page:agent"),
    pal_nav_storage => ("storage", "page:storage"),
    pal_nav_dash => ("dashboard", "page:dashboard"),
    pal_nav_procs => ("processes", "page:processes"),
    pal_nav_svcs => ("services", "page:services"),
    pal_nav_dgpu => ("nvidia", "page:dgpu"),
    pal_nav_igpu => ("intel", "page:igpu"),
    pal_nav_fanmon => ("fans & temperatures", "page:fanmon"),
    pal_nav_net => ("network", "page:network"),
    pal_nav_gpu => ("gpu mode", "page:gpu"),
    pal_nav_disp => ("display", "page:display"),
    pal_nav_gest => ("gestures", "page:gestures"),
    pal_nav_bat => ("battery", "page:battery"),
    pal_nav_auto => ("automation", "page:automation"),
    pal_nav_upd => ("updates", "page:updates"),
    pal_nav_about => ("about", "page:about"),
}

macro_rules! app_key_matrix {
    ($($fn_name:ident => ($raw:expr, $exp:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(AppResolver::norm_app_key($raw), $exp);
            }
        )+
    };
}

app_key_matrix! {
    ak_desktop => ("org.mozilla.firefox.desktop", "org.mozilla.firefox"),
    ak_gnome_scope => ("app-gnome-firefox-12345.scope", "firefox"),
    ak_flatpak_scope => ("app-flatpak-org.gnome.Calculator-98765.scope", "org.gnome.calculator"),
    ak_plain_app_scope => ("app-code-44210.scope", "code"),
    ak_service => ("asusiusd.service", "asusiusd"),
    ak_escaped_dash => ("app-foo\\x2dbar-10001.scope", "foo-bar"),
    ak_trim_spaces => ("  Google-Chrome.desktop  ", "google-chrome"),
    ak_short_suffix => ("org.example.app", "org.example.app"),
    ak_hex_uuid_suffix => ("app-gnome-terminal-server-deadbeef.scope", "terminal-server"),
    ak_uppercase => ("ASUSIUS", "asusius"),
}

macro_rules! nav_entry_matrix {
    ($($fn_name:ident => $key:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let e = find_nav_entry($key).expect("nav entry must exist");
                assert_eq!(e.key, $key);
                assert!(!e.title.is_empty());
                assert!(!e.icon_name.is_empty());
                assert!(!e.keywords.is_empty());
            }
        )+
    };
}

nav_entry_matrix! {
    nav_01 => "dashboard",
    nav_02 => "processes",
    nav_03 => "services",
    nav_04 => "cpu",
    nav_05 => "memory",
    nav_06 => "dgpu",
    nav_07 => "igpu",
    nav_08 => "fanmon",
    nav_09 => "storage",
    nav_10 => "network",
    nav_11 => "performance",
    nav_12 => "fans",
    nav_13 => "gpu",
    nav_14 => "display",
    nav_15 => "gestures",
    nav_16 => "battery",
    nav_17 => "keyboard",
    nav_18 => "automation",
    nav_19 => "agent",
    nav_20 => "updates",
    nav_21 => "about",
}

macro_rules! power_budget_matrix {
    ($($fn_name:ident => ($dis:expr, $cpu:expr, $dgpu:expr, $exp:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let got = compute_power_budget($dis, $cpu, $dgpu);
                let exp: Option<f64> = $exp;
                match (exp, got) {
                    (None, None) => {}
                    (Some(e), Some(g)) => assert!((g - e).abs() < 1e-6, "got {g}, expected {e}"),
                    _ => panic!("mismatch: expected {:?}, got {:?}", exp, got),
                }
            }
        )+
    };
}

power_budget_matrix! {
    pb_none_when_idle => (None, Some(4.0), Some(0.0), None),
    pb_zero_discharge => (Some(0.2), Some(0.1), None, None),
    pb_nan_discharge => (Some(f64::NAN), Some(4.0), None, None),
    pb_cpu_only => (Some(18.0), Some(7.5), None, Some(10.5)),
    pb_cpu_plus_dgpu => (Some(45.0), Some(15.0), Some(20.0), Some(10.0)),
    pb_clamped_zero => (Some(10.0), Some(8.0), Some(6.0), Some(0.0)),
    pb_ignores_negative_component => (Some(12.0), Some(-2.0), None, Some(12.0)),
}

macro_rules! automation_trigger_matrix {
    ($($fn_name:ident => $rule_json:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let parsed = parse_rules_from_values(&[$rule_json]).expect("canonical rule valid");
                assert_eq!(parsed.len(), 1);
                assert!(!parsed[0].summary().is_empty());
            }
        )+
    };
}

automation_trigger_matrix! {
    ar_power_ac => json!({"id":"r1","name":"AC","trigger":{"type":"power","source":"ac"},"actions":[{"type":"profile","value":"performance"}]}),
    ar_power_bat => json!({"id":"r2","name":"Bat","trigger":{"type":"power","source":"battery"},"actions":[{"type":"profile","value":"quiet"}]}),
    ar_bat_below => json!({"id":"r3","name":"Low","trigger":{"type":"battery","below":25,"hysteresis":5},"actions":[{"type":"panel_overdrive","value":false}]}),
    ar_app => json!({"id":"r4","name":"Game","trigger":{"type":"app","names":["steam"]},"actions":[{"type":"kbd_colour","colour":"#ff3355"}]}),
    ar_sched => json!({"id":"r5","name":"Night","trigger":{"type":"schedule","start":"22:00","end":"07:00","days":["mon","tue","wed","thu","fri"]},"actions":[{"type":"kbd_brightness","value":0}]}),
    ar_prof => json!({"id":"r6","name":"SilentFan","trigger":{"type":"profile","value":"quiet"},"actions":[{"type":"charge_limit","value":80}]}),
    ar_ppd_eff => json!({"id":"r7","name":"Eco","trigger":{"type":"power","source":"battery"},"actions":[{"type":"ppd","value":"power-saver"},{"type":"effect","value":"breathing"}]}),
}

#[test]
fn updates_security_filter_and_manifest_json_export_correctly() {
    let items = vec![
        mk_item("apt:openssl", "openssl", true),
        mk_item("apt:vim", "vim", false),
    ];
    assert_eq!(filter_items_security(&items, false).len(), 2);
    let sec = filter_items_security(&items, true);
    assert_eq!(sec.len(), 1);
    assert_eq!(sec[0].name, "openssl");

    let rep = UpdatesReport {
        checked_ts: 1_750_000_000.0,
        sources: vec![SourceResult {
            source: "apt".into(),
            available: true,
            reason: String::new(),
            error: String::new(),
            items,
            info: BTreeMap::new(),
            duration_s: 0.4,
        }],
        preflight: Vec::new(),
        reboot_required: true,
        reboot_reasons: vec!["linux-image-generic".into()],
        fake: false,
        ..Default::default()
    };
    let manifest = format_update_manifest_json(&rep);
    let v: serde_json::Value = serde_json::from_str(&manifest).expect("valid manifest json");
    assert_eq!(v["total_updates"], 2);
    assert_eq!(v["security_updates"], 1);
    assert_eq!(v["reboot_required"], true);
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
}

#[test]
fn about_snapshot_json_and_markdown_redact_sensitive_tokens() {
    let dmi = DmiInfo {
        sys_vendor: "ASUSTeK COMPUTER INC.".into(),
        product_name: "ASUS TUF Gaming F16".into(),
        board_name: "FX608JHR".into(),
        bios_version: "309".into(),
        ..DmiInfo::default()
    };
    let mut caps = BTreeMap::new();
    caps.insert(Capability::Profile, CapStatus::ok());
    let static_info = StaticSystemInfo {
        hostname: "secret-laptop-host".into(),
        os_name: "Ubuntu 24.04".into(),
        kernel: "7.0.13".into(),
        ..Default::default()
    };
    let tele = TelemetrySnapshot::default();
    let json_txt = format_snapshot_json(
        "1.0.0",
        &dmi,
        Some(&static_info),
        None,
        Some(&tele),
        "cairo",
        false,
        &caps,
    );
    assert!(!json_txt.contains("secret-laptop-host"));
    let parsed: serde_json::Value = serde_json::from_str(&json_txt).expect("valid snapshot json");
    assert_eq!(parsed["dmi"]["board_name"], "FX608JHR");

    let md = format_snapshot_markdown(
        "1.0.0",
        &dmi,
        Some(&static_info),
        None,
        Some(&tele),
        "cairo",
        false,
        &caps,
    );
    assert!(md.contains("# Asusius System Snapshot"));
    assert!(md.contains("## Machine Summary"));
    assert!(!md.contains("secret-laptop-host"));
    assert_eq!(
        resolve_hostname(Some("my-host")).as_deref(),
        Some("my-host")
    );
}

#[test]
fn fan_curve_palette_wcag_and_helpers_behave_cleanly() {
    let curve = FanCurve::from_lists("GPU", &[30, 50, 80], &[0, 40, 100], true).unwrap();
    assert_eq!(curve.fan, "GPU");
    assert_eq!(curve.points.len(), 3);

    let dark = ChartPalette::for_dark(true);
    let light = ChartPalette::for_dark(false);
    let fg_d = hex_to_rgb("#F4ECEE").unwrap();
    let bg_d = hex_to_rgb("#1A1315").unwrap();
    assert!(wcag_contrast_ratio(fg_d, bg_d) > 12.0);
    assert!(wcag_contrast_ratio((dark.fg.r, dark.fg.g, dark.fg.b), bg_d) > 4.5);
    assert!(wcag_contrast_ratio((light.fg.r, light.fg.g, light.fg.b), (0.98, 0.96, 0.96)) > 4.5);

    assert_eq!(
        gpu_vendor_title(Some("NVIDIA RTX"), "GPU"),
        "NVIDIA graphics"
    );
    assert_eq!(gpu_vendor_title(Some("Intel UHD"), "GPU"), "Intel graphics");
    assert_eq!(gpu_vendor_title(Some("AMD Radeon"), "GPU"), "AMD graphics");
    assert_eq!(slugify_rule_id("Quiet Night Mode!"), "quiet-night-mode");
    assert_eq!(format_hhmm(parse_hhmm("22:30", "t").unwrap()), "22:30");
    assert_eq!(normalize_hex_rgb("#aBc123").as_deref(), Some("#abc123"));
    assert!(matches!(
        ToolTier::Basic.required_level(),
        AccessLevel::ControlBasic
    ));
    assert!(matches!(
        ToolTier::High.required_level(),
        AccessLevel::ControlAll
    ));
}

macro_rules! series_contrast_matrix {
    ($($fn_name:ident => ($dark:expr, $series:expr, $min_ratio:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let p = ChartPalette::for_dark($dark);
                let c = p.series($series);
                let ratio = wcag_contrast_ratio((c.r, c.g, c.b), (p.bg_card.r, p.bg_card.g, p.bg_card.b));
                assert!(ratio >= $min_ratio, "series {} dark={} ratio {:.2} < {}", $series, $dark, ratio, $min_ratio);
            }
        )+
    };
}

series_contrast_matrix! {
    wcag_dk_primary => (true, "primary", 3.0),
    wcag_dk_gold => (true, "gold", 3.0),
    wcag_dk_slate => (true, "slate", 3.0),
    wcag_dk_sage => (true, "sage", 3.0),
    wcag_dk_mauve => (true, "mauve", 3.0),
    wcag_dk_rose => (true, "rose", 3.0),
    wcag_dk_fg => (true, "fg", 4.5),
    wcag_lt_primary => (false, "primary", 3.0),
    wcag_lt_gold => (false, "gold", 3.0),
    wcag_lt_slate => (false, "slate", 3.0),
    wcag_lt_sage => (false, "sage", 3.0),
    wcag_lt_mauve => (false, "mauve", 3.0),
    wcag_lt_rose => (false, "rose", 3.0),
    wcag_lt_fg => (false, "fg", 4.5),
}

macro_rules! access_tier_matrix {
    ($($fn_name:ident => ($lvl:expr, $tier:expr, $allowed:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let f = asusius_core::mcp::AgentAccess {
                    level: $lvl,
                    high_risk_tools: matches!($lvl, AccessLevel::ControlAll),
                    ..Default::default()
                };
                assert_eq!(f.allows($tier, 100.0), $allowed);
            }
        )+
    };
}

access_tier_matrix! {
    at_none_read => (AccessLevel::None, ToolTier::Read, false),
    at_none_basic => (AccessLevel::None, ToolTier::Basic, false),
    at_none_high => (AccessLevel::None, ToolTier::High, false),
    at_read_read => (AccessLevel::Read, ToolTier::Read, true),
    at_read_basic => (AccessLevel::Read, ToolTier::Basic, false),
    at_read_high => (AccessLevel::Read, ToolTier::High, false),
    at_basic_read => (AccessLevel::ControlBasic, ToolTier::Read, true),
    at_basic_basic => (AccessLevel::ControlBasic, ToolTier::Basic, true),
    at_basic_high => (AccessLevel::ControlBasic, ToolTier::High, false),
    at_all_read => (AccessLevel::ControlAll, ToolTier::Read, true),
    at_all_basic => (AccessLevel::ControlAll, ToolTier::Basic, true),
    at_all_high => (AccessLevel::ControlAll, ToolTier::High, true),
}

#[test]
fn app_config_defaults_stay_valid() {
    let cfg = AppConfig::default();
    assert!(!cfg.updates.skip_unreachable);
    assert!(cfg.effects.active.is_none());
}

#[test]
fn workflow_card_summary_formats_coordinated_adjustments() {
    let scenarios = asusius_core::scenarios::builtin_scenarios();
    let quiet = scenarios.iter().find(|s| s.id == "quiet-study").unwrap();
    let q_sum = asusius_gui::pages::performance::workflow_card_summary(quiet);
    assert!(q_sum.contains("Quiet profile"), "{q_sum}");
    assert!(q_sum.contains("Quiet fans"), "{q_sum}");
    assert!(q_sum.contains("Turbo boost off"), "{q_sum}");
    assert!(q_sum.contains("Keyboard low"), "{q_sum}");
    assert!(q_sum.contains("Charge cap 80%"), "{q_sum}");

    let bal = scenarios.iter().find(|s| s.id == "balanced").unwrap();
    let b_sum = asusius_gui::pages::performance::workflow_card_summary(bal);
    assert!(b_sum.contains("Balanced profile"), "{b_sum}");
    assert!(b_sum.contains("Balanced fans"), "{b_sum}");

    let max = scenarios.iter().find(|s| s.id == "docked-max").unwrap();
    let m_sum = asusius_gui::pages::performance::workflow_card_summary(max);
    assert!(m_sum.contains("Performance profile"), "{m_sum}");
    assert!(m_sum.contains("Performance fans"), "{m_sum}");
    assert!(m_sum.contains("Keyboard high"), "{m_sum}");

    let no_svc = asusius_core::ScenarioCapabilities {
        profile: true,
        service_running: false,
        ..Default::default()
    };
    let fb = asusius_gui::pages::performance::workflow_card_summary_with_caps(quiet, &no_svc);
    assert_eq!(fb, "Set Quiet profile only (background service stopped)");
}

proptest! {
    #[test]
    fn prop_compute_power_budget_never_negative(
        total in 0.6f64..150.0,
        cpu in 0.0f64..100.0,
        gpu in 0.0f64..100.0,
    ) {
        let out = compute_power_budget(Some(total), Some(cpu), Some(gpu)).unwrap();
        prop_assert!(out >= 0.0);
        prop_assert!(out <= total + 1e-9);
    }

    #[test]
    fn prop_filter_palette_is_subset(query in "[a-zA-Z0-9 ]{0,16}") {
        let all = all_palette_entries();
        let filtered = filter_palette_entries(&all, &query);
        prop_assert!(filtered.len() <= all.len());
    }
}
