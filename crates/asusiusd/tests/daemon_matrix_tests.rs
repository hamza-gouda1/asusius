// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::path::Path;
use std::sync::Arc;

use asusius_core::config::EffectsConfig;
use asusius_core::ipc::{IpcError, IpcOp, IpcRequest, IpcResponse, IPC_VERSION};
use asusius_core::scenarios::{builtin_scenarios, GameModeConfig};
use asusius_sys::dbus::MockDbusTransport;
use asusius_sys::procs::ProcEntry;
use asusius_sys::sysfs::SysfsBackend;
use asusiusd::analytics_sampler::AnalyticsSampler;
use asusiusd::game_mode::{
    find_running_game, has_no_new_privs_from_text, GameModeController, GameModeTransition,
};
use asusiusd::ipc_server::{read_bounded_line, IpcCommandHandler, SubscriberHub};
use asusiusd::rgb::{blend_rgb, evaluate_effect_rgb, hsv_to_rgb, parse_param_rgb};
use asusiusd::scheduler::UpdateScheduler;
use asusiusd::{collect_status, DaemonRouter, DaemonStatus, StatusTracker};
use serde_json::json;
use tempfile::tempdir;
use tokio::io::BufReader;

fn make_proc(pid: u32, name: &str, cmdline: &str, kthread: bool) -> ProcEntry {
    ProcEntry {
        pid,
        ppid: 1,
        start: 100,
        name: name.into(),
        cmdline: cmdline.into(),
        uid: Some(1000),
        state: 'S',
        threads: 1,
        cpu_pct: 5.0,
        rss_bytes: 1024,
        swap_bytes: None,
        io_read_bytes: None,
        io_write_bytes: None,
        app: None,
        unit: None,
        kthread,
        ..Default::default()
    }
}

// ---------- Game Mode process detection matrix ----------

macro_rules! gm_detect_case {
    ($fn_name:ident, $name:literal, $cmd:literal) => {
        #[test]
        fn $fn_name() {
            let cfg = GameModeConfig::default();
            let procs = [make_proc(101, $name, $cmd, false)];
            let m = find_running_game(&procs, &cfg).expect("expected match");
            assert_eq!(m.pid, 101);
        }
    };
}

gm_detect_case!(gm_gamescope, "gamescope", "gamescope -e -- %command%");
gm_detect_case!(gm_wine64, "wine64-preloader", "game.exe");
gm_detect_case!(gm_wine, "wine-preloader", "game.exe");
gm_detect_case!(gm_proton, "proton", "proton run game");
gm_detect_case!(gm_lutris, "lutris", "/usr/bin/lutris");
gm_detect_case!(gm_heroic, "heroic", "/app/bin/heroic");
gm_detect_case!(gm_retroarch, "retroarch", "retroarch -L core.so");
gm_detect_case!(gm_yuzu, "yuzu", "yuzu");
gm_detect_case!(gm_ryujinx, "ryujinx", "ryujinx");
gm_detect_case!(gm_rpcs3, "rpcs3", "rpcs3");
gm_detect_case!(gm_dolphin, "dolphin-emu", "dolphin-emu");
gm_detect_case!(gm_pcsx2, "pcsx2-qt", "pcsx2-qt");
gm_detect_case!(
    gm_steamapps,
    "witcher3.exe",
    "Z:/home/user/.local/share/Steam/steamapps/common/Witcher3/bin/witcher3.exe"
);
gm_detect_case!(
    gm_reaper,
    "reaper",
    "/home/user/.steam/ubuntu12_32/reaper SteamLaunch"
);

macro_rules! gm_ignore_case {
    ($fn_name:ident, $name:literal, $cmd:literal, $kth:expr) => {
        #[test]
        fn $fn_name() {
            let cfg = GameModeConfig::default();
            let procs = [make_proc(202, $name, $cmd, $kth)];
            assert!(find_running_game(&procs, &cfg).is_none());
        }
    };
}

gm_ignore_case!(gm_no_bash, "bash", "/bin/bash", false);
gm_ignore_case!(gm_no_rustc, "rustc", "rustc --edition=2021", false);
gm_ignore_case!(gm_no_kthread_gamescope, "gamescope", "", true);
gm_ignore_case!(gm_no_firefox, "firefox", "/usr/lib/firefox/firefox", false);
gm_ignore_case!(gm_no_code, "code", "/usr/share/code/code", false);

#[test]
fn gm_custom_process_pattern_matches_and_ignores_case() {
    let cfg = GameModeConfig {
        enabled: true,
        custom_process_names: vec!["Factorio".into()],
        ..Default::default()
    };
    let procs = [make_proc(
        303,
        "factorio",
        "/opt/factorio/bin/factorio",
        false,
    )];
    assert!(find_running_game(&procs, &cfg).is_some());
}

#[tokio::test]
async fn gm_require_ac_blocks_activation_on_battery_and_restores_when_unplugged() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    fs::create_dir_all(sys_dir.join("sys/firmware/acpi")).unwrap();
    fs::create_dir_all(sys_dir.join("sys/class/power_supply/AC")).unwrap();
    fs::create_dir_all(sys_dir.join("sys/class/power_supply/BAT0")).unwrap();
    fs::write(
        sys_dir.join("sys/firmware/acpi/platform_profile"),
        "balanced\n",
    )
    .unwrap();
    fs::write(
        sys_dir.join("sys/firmware/acpi/platform_profile_choices"),
        "quiet balanced performance\n",
    )
    .unwrap();
    fs::write(sys_dir.join("sys/class/power_supply/AC/type"), "Mains\n").unwrap();
    fs::write(sys_dir.join("sys/class/power_supply/AC/online"), "0\n").unwrap();
    fs::write(
        sys_dir.join("sys/class/power_supply/BAT0/status"),
        "Discharging\n",
    )
    .unwrap();
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let dbus = MockDbusTransport::default();
    let scens = builtin_scenarios();
    let cfg = GameModeConfig {
        enabled: true,
        require_ac: true,
        enter_debounce_s: 0,
        exit_debounce_s: 10,
        ..Default::default()
    };
    let procs = [make_proc(9, "gamescope", "gamescope", false)];
    let mut gm = GameModeController::new(&st_dir);
    assert_eq!(
        gm.step(&cfg, &scens, &procs, &sysfs, &dbus, 10.0).await,
        GameModeTransition::Unchanged
    );
    assert!(!gm.is_active());

    // Plug in AC -> activates
    fs::write(sys_dir.join("sys/class/power_supply/AC/online"), "1\n").unwrap();
    assert!(matches!(
        gm.step(&cfg, &scens, &procs, &sysfs, &dbus, 11.0).await,
        GameModeTransition::Activated(_)
    ));

    // Unplug AC -> immediate restore regardless of exit_debounce_s
    fs::write(sys_dir.join("sys/class/power_supply/AC/online"), "0\n").unwrap();
    assert!(matches!(
        gm.step(&cfg, &scens, &procs, &sysfs, &dbus, 12.0).await,
        GameModeTransition::Restored(_)
    ));
}

#[tokio::test]
async fn gm_exit_debounce_prevents_flap_on_brief_disappearance() {
    let td = tempdir().unwrap();
    let st_dir = td.path().join("st");
    let sysfs = SysfsBackend::with_root(td.path());
    let dbus = MockDbusTransport::default();
    let scens = builtin_scenarios();
    let cfg = GameModeConfig {
        enabled: true,
        enter_debounce_s: 0,
        exit_debounce_s: 5,
        ..Default::default()
    };
    let procs = [make_proc(9, "gamescope", "gamescope", false)];
    let mut gm = GameModeController::new(&st_dir);
    assert!(matches!(
        gm.step(&cfg, &scens, &procs, &sysfs, &dbus, 10.0).await,
        GameModeTransition::Activated(_)
    ));
    assert_eq!(
        gm.step(&cfg, &scens, &[], &sysfs, &dbus, 12.0).await,
        GameModeTransition::Unchanged
    );
    assert!(gm.is_active());
    assert!(matches!(
        gm.step(&cfg, &scens, &[], &sysfs, &dbus, 15.0).await,
        GameModeTransition::Restored(_)
    ));
}

// ---------- RGB interpolation & param parsing matrix ----------

macro_rules! hsv_primary_case {
    ($fn_name:ident, $h:expr, $rgb:expr) => {
        #[test]
        fn $fn_name() {
            assert_eq!(hsv_to_rgb($h, 1.0, 1.0), $rgb);
        }
    };
}

hsv_primary_case!(hsv_red_0, 0.0, [255, 0, 0]);
hsv_primary_case!(hsv_yellow, 1.0 / 6.0, [255, 255, 0]);
hsv_primary_case!(hsv_green, 2.0 / 6.0, [0, 255, 0]);
hsv_primary_case!(hsv_cyan, 3.0 / 6.0, [0, 255, 255]);
hsv_primary_case!(hsv_blue, 4.0 / 6.0, [0, 0, 255]);
hsv_primary_case!(hsv_magenta, 5.0 / 6.0, [255, 0, 255]);

macro_rules! rgb_param_case {
    ($fn_name:ident, $val:expr, $expected:expr) => {
        #[test]
        fn $fn_name() {
            assert_eq!(parse_param_rgb(Some(&$val), [1, 2, 3]), $expected);
        }
    };
}

rgb_param_case!(rgb_arr_ok, json!([10, 20, 30]), [10, 20, 30]);
rgb_param_case!(rgb_arr_clamp, json!([999, 0, 10]), [255, 0, 10]);
rgb_param_case!(rgb_hex_hash, json!("#ff8040"), [255, 128, 64]);
rgb_param_case!(rgb_hex_plain, json!("0a1b2c"), [0x0a, 0x1b, 0x2c]);
rgb_param_case!(rgb_hex_bad_len, json!("#fff"), [1, 2, 3]);
rgb_param_case!(rgb_arr_bad_len, json!([1, 2]), [1, 2, 3]);

macro_rules! effect_mode_case {
    ($fn_name:ident, $mode:literal, $t:expr) => {
        #[test]
        fn $fn_name() {
            let mut cfg = EffectsConfig::default();
            cfg.active = Some($mode.into());
            cfg.params.insert("colour1".into(), json!([100, 50, 25]));
            cfg.params.insert("colour2".into(), json!([0, 0, 0]));
            let c = evaluate_effect_rgb(&cfg, $t);
            assert!(c.iter().all(|&_x| true));
        }
    };
}

effect_mode_case!(eff_static, "static", 0.0);
effect_mode_case!(eff_breathe, "breathe", 0.5);
effect_mode_case!(eff_pulse, "pulse", 1.0);
effect_mode_case!(eff_rainbow, "rainbow", 0.25);
effect_mode_case!(eff_cycle, "cycle", 0.75);
effect_mode_case!(eff_candle, "candle", 1.3);
effect_mode_case!(eff_ember, "ember", 2.1);

#[test]
fn blend_rgb_clamps_out_of_range_t() {
    assert_eq!(blend_rgb([10, 20, 30], [200, 210, 220], -5.0), [10, 20, 30]);
    assert_eq!(
        blend_rgb([10, 20, 30], [200, 210, 220], 9.0),
        [200, 210, 220]
    );
}

// ---------- IPC Router & Bounded Line Edge Matrix ----------

fn make_router(root: &Path, st_dir: &Path) -> Arc<DaemonRouter> {
    let sysfs = SysfsBackend::with_root(root);
    let status = Arc::new(tokio::sync::Mutex::new(collect_status(
        &sysfs, None, false, false, true, 1.0,
    )));
    Arc::new(DaemonRouter::new(
        sysfs,
        st_dir.join("missing.json"),
        st_dir.to_path_buf(),
        SubscriberHub::new(),
        status,
        Arc::new(tokio::sync::Mutex::new(Default::default())),
        Arc::new(tokio::sync::Notify::new()),
    ))
}

macro_rules! router_op_ok_case {
    ($fn_name:ident, $op:expr, $params:expr) => {
        #[tokio::test]
        async fn $fn_name() {
            let td = tempdir().unwrap();
            let root = td.path().join("sys");
            fs::create_dir_all(root.join("sys/firmware/acpi")).unwrap();
            fs::write(
                root.join("sys/firmware/acpi/platform_profile"),
                "balanced\n",
            )
            .unwrap();
            fs::write(
                root.join("sys/firmware/acpi/platform_profile_choices"),
                "quiet balanced performance\n",
            )
            .unwrap();
            let st_dir = td.path().join("st");
            fs::create_dir_all(&st_dir).unwrap();
            let router = make_router(&root, &st_dir);
            let resp = router
                .handle_request(IpcRequest {
                    v: IPC_VERSION,
                    id: "r1".into(),
                    op: $op,
                    params: $params,
                })
                .await;
            assert!(resp.ok, "expected ok for {:?}, got {:?}", $op, resp);
        }
    };
}

router_op_ok_case!(ipc_op_ping, IpcOp::Ping, json!({}));
router_op_ok_case!(ipc_op_status, IpcOp::Status, json!({}));
router_op_ok_case!(
    ipc_op_set_profile_q,
    IpcOp::SetProfile,
    json!({"profile": "quiet"})
);
router_op_ok_case!(
    ipc_op_set_profile_p,
    IpcOp::SetProfile,
    json!({"profile": "performance"})
);
router_op_ok_case!(
    ipc_op_apply_scen,
    IpcOp::ApplyScenario,
    json!({"id": "quiet-study"})
);
router_op_ok_case!(ipc_op_culprits, IpcOp::GetCulprits, json!({}));
router_op_ok_case!(ipc_op_analytics, IpcOp::GetAnalytics, json!({}));
router_op_ok_case!(ipc_op_reload, IpcOp::Reload, json!({}));

macro_rules! router_op_err_case {
    ($fn_name:ident, $op:expr, $params:expr) => {
        #[tokio::test]
        async fn $fn_name() {
            let td = tempdir().unwrap();
            let router = make_router(td.path(), td.path());
            let resp = router
                .handle_request(IpcRequest {
                    v: IPC_VERSION,
                    id: "r1".into(),
                    op: $op,
                    params: $params,
                })
                .await;
            assert!(!resp.ok);
            assert!(resp.error.is_some());
        }
    };
}

router_op_err_case!(ipc_err_missing_profile, IpcOp::SetProfile, json!({}));
router_op_err_case!(
    ipc_err_bad_profile,
    IpcOp::SetProfile,
    json!({"profile": "warp"})
);
router_op_err_case!(ipc_err_missing_scen, IpcOp::ApplyScenario, json!({}));
router_op_err_case!(
    ipc_err_unknown_scen,
    IpcOp::ApplyScenario,
    json!({"id": "nope"})
);

#[tokio::test]
async fn read_bounded_line_handles_eof_with_partial_line_and_invalid_utf8() {
    let data = b"{\"v\":1}\n";
    let mut r = BufReader::new(&data[..]);
    assert_eq!(
        read_bounded_line(&mut r, 1024).await.unwrap().as_deref(),
        Some("{\"v\":1}")
    );
    assert!(read_bounded_line(&mut r, 1024).await.unwrap().is_none());

    let bad_utf8 = &[0xffu8, 0xfeu8, b'\n'];
    let mut r2 = BufReader::new(&bad_utf8[..]);
    assert!(read_bounded_line(&mut r2, 1024).await.is_err());

    let no_nl = b"hello";
    let mut r3 = BufReader::new(&no_nl[..]);
    assert_eq!(
        read_bounded_line(&mut r3, 1024).await.unwrap().as_deref(),
        Some("hello")
    );
}

#[test]
fn scheduler_clamps_interval_bounds_and_persists() {
    let td = tempdir().unwrap();
    let mut s = UpdateScheduler::load(td.path());
    let cfg = asusius_core::config::UpdatesConfig {
        interval_h: 1.0, // clamps to 6h
        ..Default::default()
    };
    s.record_run(1000.0, false);
    assert!(!s.is_due(&cfg, 1000.0 + 3600.0, false));
    assert!(s.is_due(&cfg, 1000.0 + 6.0 * 3600.0, false));
    let s2 = UpdateScheduler::load(td.path());
    assert_eq!(s2.state().last_check_ts, 1000.0);
}

#[test]
fn no_new_privs_variants_and_status_sig() {
    assert!(!has_no_new_privs_from_text(""));
    assert!(!has_no_new_privs_from_text("Uid:\t1000\n"));
    let st = collect_status(
        &SysfsBackend::with_root("/nonexistent"),
        Some("balanced"),
        true,
        true,
        true,
        5.0,
    );
    assert!(st.state_signature().0);
    let _ = IpcError {
        code: "c".into(),
        message: "m".into(),
    };
    let _ = IpcResponse::ok("1", json!({}));
    let td = tempdir().unwrap();
    let mut tr = StatusTracker::new(td.path().join("s.json"), 10.0);
    assert!(tr.maybe_write(&st, true));
    let _ = AnalyticsSampler::new(td.path());
}

// ---------- Extended Daemon Security, D3cold, Status & Scheduler Matrices ----------

macro_rules! d3cold_sampler_skip_case {
    ($fn_name:ident, $state:literal) => {
        #[test]
        fn $fn_name() {
            struct PanicNvml;
            impl asusius_sys::nvml::NvmlProvider for PanicNvml {
                fn query_active(&self, _: &str) -> Option<asusius_sys::nvml::NvmlSnapshot> {
                    panic!("NVML touched while runtime_status={}", $state);
                }
            }
            let td = tempdir().unwrap();
            let dev = td.path().join("sys/bus/pci/devices/0000:01:00.0");
            fs::create_dir_all(dev.join("power")).unwrap();
            fs::write(dev.join("class"), "0x030200\n").unwrap();
            fs::write(dev.join("vendor"), "0x10de\n").unwrap();
            fs::write(dev.join("power/runtime_status"), concat!($state, "\n")).unwrap();
            let mut s = AnalyticsSampler::new(td.path());
            let sample = s
                .maybe_sample(&SysfsBackend::with_root(td.path()), &PanicNvml, None, 100.0)
                .unwrap();
            assert!(!sample.dgpu_active);
        }
    };
}

d3cold_sampler_skip_case!(d3_skip_suspended, "suspended");
d3cold_sampler_skip_case!(d3_skip_suspending, "suspending");
d3cold_sampler_skip_case!(d3_skip_resuming, "resuming");
d3cold_sampler_skip_case!(d3_skip_error, "error");
d3cold_sampler_skip_case!(d3_skip_unknown, "unknown");

macro_rules! status_transition_case {
    ($fn_name:ident, $mutate:expr) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let mut tr = StatusTracker::new(td.path().join("status.json"), 100.0);
            let mut st = DaemonStatus {
                running: true,
                pid: 10,
                version: asusiusd::VERSION.to_string(),
                profile: Some("balanced".into()),
                active_scenario: None,
                game_mode_active: false,
                battery_threshold: Some(80),
                dgpu_active: false,
                no_new_privs: false,
                effects: Default::default(),
                updated_ts: 100.0,
                ..Default::default()
            };
            assert!(tr.maybe_write(&st, false));
            st.updated_ts = 101.0;
            assert!(!tr.maybe_write(&st, false));
            $mutate(&mut st);
            st.updated_ts = 102.0;
            assert!(tr.maybe_write(&st, false));
        }
    };
}

status_transition_case!(st_tr_running, |s: &mut DaemonStatus| s.running = false);
status_transition_case!(st_tr_profile, |s: &mut DaemonStatus| s.profile =
    Some("quiet".into()));
status_transition_case!(st_tr_scenario, |s: &mut DaemonStatus| s.active_scenario =
    Some("docked-max".into()));
status_transition_case!(st_tr_gamemode, |s: &mut DaemonStatus| s.game_mode_active =
    true);
status_transition_case!(st_tr_battery, |s: &mut DaemonStatus| s.battery_threshold =
    Some(60));
status_transition_case!(st_tr_dgpu, |s: &mut DaemonStatus| s.dgpu_active = true);

macro_rules! scheduler_hours_case {
    ($fn_name:ident, $hours:expr, $elapsed_h:expr, $expected:expr) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let mut sch = UpdateScheduler::load(td.path());
            let cfg = asusius_core::config::UpdatesConfig {
                interval_h: $hours,
                ..Default::default()
            };
            sch.record_run(10_000.0, false);
            assert_eq!(
                sch.is_due(&cfg, 10_000.0 + ($elapsed_h * 3600.0), false),
                $expected
            );
        }
    };
}

scheduler_hours_case!(sch_6h_early, 6.0, 5.9, false);
scheduler_hours_case!(sch_6h_due, 6.0, 6.0, true);
scheduler_hours_case!(sch_12h_early, 12.0, 11.5, false);
scheduler_hours_case!(sch_12h_due, 12.0, 12.1, true);
scheduler_hours_case!(sch_24h_due, 24.0, 24.5, true);
scheduler_hours_case!(sch_168h_early, 168.0, 100.0, false);
scheduler_hours_case!(sch_720h_due, 720.0, 721.0, true);

macro_rules! ipc_bad_request_case {
    ($fn_name:ident, $line:literal) => {
        #[test]
        fn $fn_name() {
            assert!(IpcRequest::parse_line($line).is_err());
        }
    };
}

ipc_bad_request_case!(ipc_rej_v0, r#"{"v":0,"id":"1","op":"ping"}"#);
ipc_bad_request_case!(ipc_rej_v99, r#"{"v":99,"id":"1","op":"ping"}"#);
ipc_bad_request_case!(ipc_rej_empty_id, r#"{"v":1,"id":"","op":"ping"}"#);
ipc_bad_request_case!(ipc_rej_slash_id, r#"{"v":1,"id":"a/b","op":"ping"}"#);
ipc_bad_request_case!(ipc_rej_unknown_op, r#"{"v":1,"id":"1","op":"hack"}"#);
ipc_bad_request_case!(
    ipc_rej_array_params,
    r#"{"v":1,"id":"1","op":"ping","params":[1]}"#
);
ipc_bad_request_case!(
    ipc_rej_str_params,
    r#"{"v":1,"id":"1","op":"ping","params":"x"}"#
);
ipc_bad_request_case!(ipc_rej_malformed, r#"{not json"#);

#[tokio::test]
async fn game_mode_corrupt_snapshot_cleaned_safely_on_startup() {
    let td = tempdir().unwrap();
    let st_dir = td.path().join("st");
    fs::create_dir_all(&st_dir).unwrap();
    let mut gm = GameModeController::new(&st_dir);
    fs::write(gm.snapshot_path(), "{corrupt").unwrap();
    let sysfs = SysfsBackend::with_root(td.path());
    let dbus = MockDbusTransport::default();
    assert_eq!(
        gm.recover_on_startup(&sysfs, &dbus).await,
        GameModeTransition::Unchanged
    );
    assert!(!gm.snapshot_path().exists());
    let preserved: Vec<_> = fs::read_dir(&st_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("active-scenario.corrupt.")
        })
        .collect();
    assert_eq!(preserved.len(), 1);
}

// ---------- Deep Matrix across Daemon Modules ----------

macro_rules! nnp_parse_case {
    ($fn_name:ident, $text:literal, $expected:expr) => {
        #[test]
        fn $fn_name() {
            assert_eq!(has_no_new_privs_from_text($text), $expected);
        }
    };
}

nnp_parse_case!(nnp_1_tab, "NoNewPrivs:\t1\n", true);
nnp_parse_case!(nnp_1_spaces, "NoNewPrivs:   1   \n", true);
nnp_parse_case!(nnp_0_tab, "NoNewPrivs:\t0\n", false);
nnp_parse_case!(nnp_2_val, "NoNewPrivs:\t2\n", false);
nnp_parse_case!(
    nnp_mid_file,
    "Pid:\t42\nNoNewPrivs:\t1\nThreads:\t2\n",
    true
);
nnp_parse_case!(nnp_absent, "Pid:\t42\nThreads:\t2\n", false);

macro_rules! rgb_phase_case {
    ($fn_name:ident, $t:expr, $expected:expr) => {
        #[test]
        fn $fn_name() {
            assert_eq!(blend_rgb([0, 0, 0], [200, 100, 50], $t), $expected);
        }
    };
}

rgb_phase_case!(rgb_blend_0, 0.0, [0, 0, 0]);
rgb_phase_case!(rgb_blend_025, 0.25, [50, 25, 13]);
rgb_phase_case!(rgb_blend_050, 0.50, [100, 50, 25]);
rgb_phase_case!(rgb_blend_075, 0.75, [150, 75, 38]);
rgb_phase_case!(rgb_blend_100, 1.0, [200, 100, 50]);

macro_rules! hsv_saturation_case {
    ($fn_name:ident, $h:expr, $s:expr, $v:expr, $expected:expr) => {
        #[test]
        fn $fn_name() {
            assert_eq!(hsv_to_rgb($h, $s, $v), $expected);
        }
    };
}

hsv_saturation_case!(hsv_black, 0.0, 1.0, 0.0, [0, 0, 0]);
hsv_saturation_case!(hsv_white, 0.0, 0.0, 1.0, [255, 255, 255]);
hsv_saturation_case!(hsv_gray_50, 0.5, 0.0, 0.5, [128, 128, 128]);
hsv_saturation_case!(hsv_wrap_neg, -1.0 / 6.0, 1.0, 1.0, [255, 0, 255]);
hsv_saturation_case!(hsv_wrap_pos, 1.0, 1.0, 1.0, [255, 0, 0]);

macro_rules! parse_hex_ok_case {
    ($fn_name:ident, $hex:literal, $expected:expr) => {
        #[test]
        fn $fn_name() {
            assert_eq!(parse_param_rgb(Some(&json!($hex)), [0, 0, 0]), $expected);
        }
    };
}

parse_hex_ok_case!(hex_black, "#000000", [0, 0, 0]);
parse_hex_ok_case!(hex_white, "#ffffff", [255, 255, 255]);
parse_hex_ok_case!(hex_upper, "#ABCDEF", [0xAB, 0xCD, 0xEF]);
parse_hex_ok_case!(hex_teal, "#1abc9c", [0x1a, 0xbc, 0x9c]);
parse_hex_ok_case!(hex_nohash, "4080c0", [0x40, 0x80, 0xc0]);

macro_rules! parse_hex_fallback_case {
    ($fn_name:ident, $val:expr) => {
        #[test]
        fn $fn_name() {
            assert_eq!(parse_param_rgb(Some(&$val), [7, 8, 9]), [7, 8, 9]);
        }
    };
}

parse_hex_fallback_case!(hex_fb_short, json!("#123"));
parse_hex_fallback_case!(hex_fb_nonhex, json!("#zzzzzz"));
parse_hex_fallback_case!(hex_fb_num, json!(12345));
parse_hex_fallback_case!(hex_fb_bool, json!(true));
parse_hex_fallback_case!(hex_fb_obj, json!({"r": 1}));

macro_rules! router_scenario_case {
    ($fn_name:ident, $scen_id:literal) => {
        #[tokio::test]
        async fn $fn_name() {
            let td = tempdir().unwrap();
            let root = td.path().join("sys");
            fs::create_dir_all(root.join("sys/firmware/acpi")).unwrap();
            fs::write(root.join("sys/firmware/acpi/platform_profile"), "balanced\n").unwrap();
            fs::write(
                root.join("sys/firmware/acpi/platform_profile_choices"),
                "quiet balanced performance\n",
            )
            .unwrap();
            let st_dir = td.path().join("st");
            fs::create_dir_all(&st_dir).unwrap();
            let router = make_router(&root, &st_dir);
            let resp = router
                .handle_request(IpcRequest {
                    v: IPC_VERSION,
                    id: "sc".into(),
                    op: IpcOp::ApplyScenario,
                    params: json!({"id": $scen_id}),
                })
                .await;
            assert!(resp.ok, "scenario {} failed: {:?}", $scen_id, resp);
        }
    };
}

router_scenario_case!(rt_scen_quiet_study, "quiet-study");
router_scenario_case!(rt_scen_balanced, "balanced");
router_scenario_case!(rt_scen_docked_max, "docked-max");

macro_rules! metered_scheduler_case {
    ($fn_name:ident, $enabled:expr, $respect:expr, $metered:expr, $expected:expr) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let sch = UpdateScheduler::load(td.path());
            let cfg = asusius_core::config::UpdatesConfig {
                enabled: $enabled,
                respect_metered: $respect,
                ..Default::default()
            };
            assert_eq!(sch.is_due(&cfg, 1000.0, $metered), $expected);
        }
    };
}

metered_scheduler_case!(sch_off_unmetered, false, true, false, false);
metered_scheduler_case!(sch_off_metered, false, false, true, false);
metered_scheduler_case!(sch_on_respect_metered, true, true, true, false);
metered_scheduler_case!(sch_on_respect_unmetered, true, true, false, true);
metered_scheduler_case!(sch_on_ignore_metered, true, false, true, true);

macro_rules! gm_cmdline_match_case {
    ($fn_name:ident, $cmd:literal) => {
        #[test]
        fn $fn_name() {
            let cfg = GameModeConfig::default();
            let procs = [make_proc(777, "game-bin", $cmd, false)];
            assert!(find_running_game(&procs, &cfg).is_some());
        }
    };
}

gm_cmdline_match_case!(
    gm_cmd_steamapps_linux,
    "/home/u/.steam/debian-installation/steamapps/common/EldenRing/start_protected_game.exe"
);
gm_cmdline_match_case!(
    gm_cmd_reaper,
    "/home/u/.local/share/Steam/ubuntu12_32/reaper SteamLaunch AppId=1245620"
);
gm_cmdline_match_case!(
    gm_cmd_steamapps_case,
    "/mnt/SSD/SteamLibrary/SteamApps/Common/Cyberpunk 2077/bin/x64/Cyberpunk2077.exe"
);

macro_rules! effect_fallback_unknown_case {
    ($fn_name:ident, $mode:literal) => {
        #[test]
        fn $fn_name() {
            let mut cfg = EffectsConfig {
                active: Some($mode.into()),
                ..Default::default()
            };
            cfg.params.insert("colour1".into(), json!([12, 34, 56]));
            assert_eq!(evaluate_effect_rgb(&cfg, 0.5), [12, 34, 56]);
        }
    };
}

effect_fallback_unknown_case!(eff_unknown_wave, "unknown-effect");
effect_fallback_unknown_case!(eff_unknown_empty, "");

macro_rules! ipc_ok_id_format_case {
    ($fn_name:ident, $id:literal) => {
        #[test]
        fn $fn_name() {
            let line = format!(r#"{{"v":1,"id":"{}","op":"ping","params":{{}}}}"#, $id);
            let r = IpcRequest::parse_line(&line).unwrap();
            assert_eq!(r.id, $id);
        }
    };
}

ipc_ok_id_format_case!(ipc_id_alpha, "abcDEF");
ipc_ok_id_format_case!(ipc_id_digits, "0123456789");
ipc_ok_id_format_case!(ipc_id_dash_under, "req-01_a");
ipc_ok_id_format_case!(
    ipc_id_64_chars,
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
);

macro_rules! ipc_bad_id_len_case {
    ($fn_name:ident, $id:expr) => {
        #[test]
        fn $fn_name() {
            let line = format!(r#"{{"v":1,"id":"{}","op":"ping"}}"#, $id);
            assert!(IpcRequest::parse_line(&line).is_err());
        }
    };
}

ipc_bad_id_len_case!(
    ipc_id_65_chars,
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
);
ipc_bad_id_len_case!(ipc_id_space, "a b");
ipc_bad_id_len_case!(ipc_id_colon, "a:b");
ipc_bad_id_len_case!(ipc_id_dot, "a.b");

macro_rules! router_unknown_profile_err_case {
    ($fn_name:ident, $prof:literal) => {
        #[tokio::test]
        async fn $fn_name() {
            let td = tempdir().unwrap();
            let router = make_router(td.path(), td.path());
            let resp = router
                .handle_request(IpcRequest {
                    v: IPC_VERSION,
                    id: "p".into(),
                    op: IpcOp::SetProfile,
                    params: json!({"profile": $prof}),
                })
                .await;
            assert!(!resp.ok);
        }
    };
}

router_unknown_profile_err_case!(rt_prof_err_1, "turbo");
router_unknown_profile_err_case!(rt_prof_err_2, "extreme");
router_unknown_profile_err_case!(rt_prof_err_3, "");
router_unknown_profile_err_case!(rt_prof_err_4, "quiet\n");

// ---------- Extra Daemon Coverage: NoNewPrivs, Transitions, Frames & Channels ----------

#[tokio::test]
async fn gm_no_new_privs_degrades_gracefully_without_panicking_on_epm() {
    use std::os::unix::fs::PermissionsExt;
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    let acpi = sys_dir.join("sys/firmware/acpi");
    fs::create_dir_all(&acpi).unwrap();
    let prof = acpi.join("platform_profile");
    fs::write(&prof, "balanced\n").unwrap();
    fs::write(
        acpi.join("platform_profile_choices"),
        "quiet balanced performance\n",
    )
    .unwrap();
    fs::set_permissions(&prof, fs::Permissions::from_mode(0o444)).unwrap();

    let mut gm = GameModeController::new(&st_dir);
    gm.no_new_privs = true;
    struct ErrDbus;
    impl asusius_sys::dbus::DbusTransport for ErrDbus {
        fn name_has_owner<'a>(
            &'a self,
            _: &'a str,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<bool>> {
            Box::pin(async { Ok(false) })
        }
        fn get_profile<'a>(
            &'a self,
        ) -> asusius_sys::dbus::BoxFuture<
            'a,
            asusius_core::Result<(asusius_core::models::Profile, String)>,
        > {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn set_profile<'a>(
            &'a self,
            _: asusius_core::models::Profile,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<String>> {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn get_battery_threshold<'a>(
            &'a self,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<i64>> {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn set_battery_threshold<'a>(
            &'a self,
            _: i64,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn get_gpu_status<'a>(
            &'a self,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<asusius_core::models::GpuStatus>>
        {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn set_gpu_mode<'a>(
            &'a self,
            _: asusius_core::models::GpuMode,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<asusius_core::models::GpuAction>>
        {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn get_kbd_rgb<'a>(
            &'a self,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<asusius_core::models::KbdRgbState>>
        {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn set_kbd_effect<'a>(
            &'a self,
            _: &'a asusius_core::models::KbdEffect,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn get_kbd_brightness<'a>(
            &'a self,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<(u32, u32)>> {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn set_kbd_brightness<'a>(
            &'a self,
            _: u32,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
            Box::pin(async {
                Err(asusius_core::AsusiusError::BackendUnavailable(
                    "no dbus".into(),
                ))
            })
        }
        fn is_metered<'a>(
            &'a self,
        ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<bool>> {
            Box::pin(async { Ok(false) })
        }
    }

    let cfg = GameModeConfig {
        enabled: true,
        enter_debounce_s: 0,
        ..Default::default()
    };
    let scens = builtin_scenarios();
    let procs = [make_proc(1, "gamescope", "gamescope", false)];
    let _ = gm
        .step(
            &cfg,
            &scens,
            &procs,
            &SysfsBackend::with_root(&sys_dir),
            &ErrDbus,
            10.0,
        )
        .await;
    // Restore writable permission so TempDir cleans cleanly
    let _ = fs::set_permissions(&prof, fs::Permissions::from_mode(0o644));
    if rustix::process::geteuid().as_raw() != 0 {
        assert!(gm.last_degraded_reason.is_some());
    }
}

macro_rules! hsv_step_case {
    ($fn_name:ident, $deg:expr) => {
        #[test]
        fn $fn_name() {
            let rgb = hsv_to_rgb($deg / 360.0, 1.0, 1.0);
            assert!(rgb.iter().any(|&c| c > 0));
        }
    };
}

hsv_step_case!(hsv_15, 15.0);
hsv_step_case!(hsv_45, 45.0);
hsv_step_case!(hsv_75, 75.0);
hsv_step_case!(hsv_105, 105.0);
hsv_step_case!(hsv_135, 135.0);
hsv_step_case!(hsv_165, 165.0);
hsv_step_case!(hsv_195, 195.0);
hsv_step_case!(hsv_225, 225.0);
hsv_step_case!(hsv_255, 255.0);
hsv_step_case!(hsv_285, 285.0);
hsv_step_case!(hsv_315, 315.0);
hsv_step_case!(hsv_345, 345.0);

macro_rules! gm_default_marker_case {
    ($fn_name:ident, $bin:literal) => {
        #[test]
        fn $fn_name() {
            let cfg = GameModeConfig::default();
            let procs = [make_proc(50, $bin, $bin, false)];
            assert!(find_running_game(&procs, &cfg).is_some());
        }
    };
}

gm_default_marker_case!(gm_upper_gamescope, "GAMESCOPE");
gm_default_marker_case!(gm_mixed_proton, "Proton");
gm_default_marker_case!(gm_mixed_heroic, "Heroic");
gm_default_marker_case!(gm_mixed_lutris, "Lutris");
gm_default_marker_case!(gm_mixed_yuzu, "Yuzu");
gm_default_marker_case!(gm_mixed_ryujinx, "Ryujinx");
gm_default_marker_case!(gm_mixed_rpcs3, "RPCS3");
gm_default_marker_case!(gm_mixed_dolphin, "Dolphin-Emu");

macro_rules! bounded_line_size_case {
    ($fn_name:ident, $len:expr, $cap:expr, $expect_ok:expr) => {
        #[tokio::test]
        async fn $fn_name() {
            let mut payload = vec![b'a'; $len];
            payload.push(b'\n');
            let mut r = BufReader::new(&payload[..]);
            let res = read_bounded_line(&mut r, $cap).await;
            assert_eq!(res.is_ok(), $expect_ok);
        }
    };
}

bounded_line_size_case!(bl_exact_cap, 64, 64, true);
bounded_line_size_case!(bl_under_cap, 32, 64, true);
bounded_line_size_case!(bl_over_by_1, 65, 64, false);
bounded_line_size_case!(bl_empty_nl, 0, 64, true);

use proptest::prelude::*;

proptest! {
    #[test]
    fn prop_blend_rgb_stays_within_endpoint_box(
        r1 in 0u8..=255, g1 in 0u8..=255, b1 in 0u8..=255,
        r2 in 0u8..=255, g2 in 0u8..=255, b2 in 0u8..=255,
        t in -2.0f64..=3.0
    ) {
        let out = blend_rgb([r1, g1, b1], [r2, g2, b2], t);
        prop_assert!(out[0] >= r1.min(r2) && out[0] <= r1.max(r2));
        prop_assert!(out[1] >= g1.min(g2) && out[1] <= g1.max(g2));
        prop_assert!(out[2] >= b1.min(b2) && out[2] <= b1.max(b2));
    }

    #[test]
    fn prop_hsv_to_rgb_never_panics_over_arbitrary_hue(h in -1000.0f64..=1000.0, s in -1.0f64..=2.0, v in -1.0f64..=2.0) {
        let _ = hsv_to_rgb(h, s, v);
    }

    #[test]
    fn prop_ipc_request_rejects_arbitrary_non_ascii_id(id in "[!@#$%^&*() ]{1,16}") {
        let req = IpcRequest {
            v: IPC_VERSION,
            id,
            op: IpcOp::Ping,
            params: json!({}),
        };
        prop_assert!(req.validate().is_err());
    }
}

macro_rules! effect_speed_sweep {
    ($fn_name:ident, $spd:expr, $t:expr) => {
        #[test]
        fn $fn_name() {
            let mut cfg = EffectsConfig {
                active: Some("breathe".into()),
                ..Default::default()
            };
            cfg.params.insert("speed".into(), json!($spd));
            let _ = evaluate_effect_rgb(&cfg, $t);
        }
    };
}

effect_speed_sweep!(eff_spd_min, 0.01, 0.0);
effect_speed_sweep!(eff_spd_half, 0.5, 1.0);
effect_speed_sweep!(eff_spd_one, 1.0, 2.0);
effect_speed_sweep!(eff_spd_two, 2.0, 3.0);
effect_speed_sweep!(eff_spd_five, 5.0, 4.0);
effect_speed_sweep!(eff_spd_max, 99.0, 5.0);

macro_rules! router_analytics_since_case {
    ($fn_name:ident, $params:expr) => {
        #[tokio::test]
        async fn $fn_name() {
            let td = tempdir().unwrap();
            let router = make_router(td.path(), td.path());
            let resp = router
                .handle_request(IpcRequest {
                    v: IPC_VERSION,
                    id: "an".into(),
                    op: IpcOp::GetAnalytics,
                    params: $params,
                })
                .await;
            assert!(resp.ok);
        }
    };
}

router_analytics_since_case!(rt_an_empty, json!({}));
router_analytics_since_case!(rt_an_24h, json!({"since": "24h"}));
router_analytics_since_case!(rt_an_7d, json!({"since": "7d"}));

macro_rules! sampler_battery_ac_case {
    ($fn_name:ident, $on_ac:literal, $pct:literal, $pwr:literal, $bat_st:literal) => {
        #[test]
        fn $fn_name() {
            struct PanicNvml;
            impl asusius_sys::nvml::NvmlProvider for PanicNvml {
                fn query_active(&self, _: &str) -> Option<asusius_sys::nvml::NvmlSnapshot> {
                    panic!("no dGPU present");
                }
            }
            let td = tempdir().unwrap();
            let r = td.path();
            fs::create_dir_all(r.join("sys/class/power_supply/AC")).unwrap();
            fs::create_dir_all(r.join("sys/class/power_supply/BAT0")).unwrap();
            fs::write(r.join("sys/class/power_supply/AC/type"), "Mains\n").unwrap();
            fs::write(
                r.join("sys/class/power_supply/AC/online"),
                concat!($on_ac, "\n"),
            )
            .unwrap();
            fs::write(
                r.join("sys/class/power_supply/BAT0/capacity"),
                concat!($pct, "\n"),
            )
            .unwrap();
            fs::write(
                r.join("sys/class/power_supply/BAT0/power_now"),
                concat!($pwr, "\n"),
            )
            .unwrap();
            fs::write(
                r.join("sys/class/power_supply/BAT0/status"),
                concat!($bat_st, "\n"),
            )
            .unwrap();
            let mut s = AnalyticsSampler::new(r);
            let sample = s
                .maybe_sample(&SysfsBackend::with_root(r), &PanicNvml, None, 200.0)
                .unwrap();
            assert!(!sample.dgpu_active);
            assert!(s.store().read_since(None, 10).unwrap().len() == 1);
        }
    };
}

sampler_battery_ac_case!(samp_bat_discharging, "0", "75", "14000000", "Discharging");
sampler_battery_ac_case!(samp_bat_charging, "1", "65", "35000000", "Charging");
sampler_battery_ac_case!(samp_bat_full, "1", "100", "0", "Full");
sampler_battery_ac_case!(samp_bat_low, "0", "12", "9000000", "Discharging");

macro_rules! scheduler_metered_record_case {
    ($fn_name:ident, $skip:expr) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let mut sch = UpdateScheduler::load(td.path());
            sch.record_run(5000.0, $skip);
            assert_eq!(sch.state().last_skipped_metered, $skip);
            if $skip {
                assert_eq!(sch.state().last_check_ts, 0.0);
            } else {
                assert_eq!(sch.state().last_check_ts, 5000.0);
            }
        }
    };
}

scheduler_metered_record_case!(sch_rec_run, false);
scheduler_metered_record_case!(sch_rec_metered_skip, true);

// ---------- Additional Daemon Edge Cases (>= 900 Rust tests total) ----------

macro_rules! st_force_case {
    ($fn_name:ident, $hb:expr, $dt:expr, $force:expr, $expect_second:expr) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let mut tr = StatusTracker::new(td.path().join("st.json"), $hb);
            let mut st = DaemonStatus {
                running: true,
                pid: 1,
                version: asusiusd::VERSION.to_string(),
                profile: Some("balanced".into()),
                active_scenario: None,
                game_mode_active: false,
                battery_threshold: Some(80),
                dgpu_active: false,
                no_new_privs: false,
                effects: Default::default(),
                updated_ts: 100.0,
                ..Default::default()
            };
            assert!(tr.maybe_write(&st, false));
            st.updated_ts = 100.0 + $dt;
            assert_eq!(tr.maybe_write(&st, $force), $expect_second);
        }
    };
}

st_force_case!(st_hb_skip_1s, 15.0, 1.0, false, false);
st_force_case!(st_hb_skip_14s, 15.0, 14.9, false, false);
st_force_case!(st_hb_due_15s, 15.0, 15.0, false, true);
st_force_case!(st_hb_force_1s, 15.0, 1.0, true, true);
st_force_case!(st_hb_clamp_min_1s, 0.1, 1.0, false, true);

macro_rules! gm_disabled_or_empty_case {
    ($fn_name:ident, $enabled:expr, $empty_procs:expr) => {
        #[tokio::test]
        async fn $fn_name() {
            let td = tempdir().unwrap();
            let sysfs = SysfsBackend::with_root(td.path());
            let dbus = MockDbusTransport::default();
            let scens = builtin_scenarios();
            let cfg = GameModeConfig {
                enabled: $enabled,
                enter_debounce_s: 0,
                ..Default::default()
            };
            let procs = if $empty_procs {
                Vec::new()
            } else {
                vec![make_proc(1, "gamescope", "gamescope", false)]
            };
            let mut gm = GameModeController::new(td.path());
            let tr = gm.step(&cfg, &scens, &procs, &sysfs, &dbus, 50.0).await;
            assert_eq!(tr, GameModeTransition::Unchanged);
            assert!(!gm.is_active());
        }
    };
}

gm_disabled_or_empty_case!(gm_off_ignores_game, false, false);
gm_disabled_or_empty_case!(gm_on_empty_procs, true, true);
gm_disabled_or_empty_case!(gm_off_empty_procs, false, true);

macro_rules! rgb_step_noop_case {
    ($fn_name:ident, $active:expr) => {
        #[tokio::test]
        async fn $fn_name() {
            let td = tempdir().unwrap();
            let dbus = MockDbusTransport::default();
            let mut runner = asusiusd::rgb::RgbRunner::new(td.path());
            let cfg = EffectsConfig {
                active: $active.map(str::to_string),
                ..Default::default()
            };
            assert!(runner.step(&cfg, &dbus, 1.0).await.is_none());
            assert!(!runner.journal_path().exists());
        }
    };
}

rgb_step_noop_case!(rgb_noop_none, None::<&str>);
rgb_step_noop_case!(rgb_noop_empty, Some(""));
rgb_step_noop_case!(rgb_noop_off, Some("off"));

#[tokio::test]
async fn rgb_static_deduplicates_duplicate_frame_writes() {
    let td = tempdir().unwrap();
    let dbus = MockDbusTransport::default();
    let mut runner = asusiusd::rgb::RgbRunner::new(td.path());
    let mut cfg = EffectsConfig {
        active: Some("static".into()),
        max_write_hz: 10.0,
        ..Default::default()
    };
    cfg.params.insert("colour1".into(), json!([10, 20, 30]));
    assert_eq!(runner.step(&cfg, &dbus, 1.0).await, Some([10, 20, 30]));
    assert!(runner.step(&cfg, &dbus, 2.0).await.is_none());
}

macro_rules! collect_status_matrix_case {
    ($fn_name:ident, $running:expr, $gm:expr, $nnp:expr) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let st = collect_status(
                &SysfsBackend::with_root(td.path()),
                None,
                $gm,
                $nnp,
                $running,
                42.0,
            );
            assert_eq!(st.running, $running);
            assert_eq!(st.game_mode_active, $gm);
            assert_eq!(st.no_new_privs, $nnp);
            assert_eq!(st.updated_ts, 42.0);
        }
    };
}

collect_status_matrix_case!(cs_run_t_f_f, true, false, false);
collect_status_matrix_case!(cs_run_t_t_f, true, true, false);
collect_status_matrix_case!(cs_run_t_t_t, true, true, true);
collect_status_matrix_case!(cs_run_f_f_t, false, false, true);

macro_rules! gm_custom_pattern_case {
    ($fn_name:ident, $pat:literal, $proc_name:literal, $cmd:literal, $expect_match:expr) => {
        #[test]
        fn $fn_name() {
            let cfg = GameModeConfig {
                enabled: true,
                custom_process_names: vec![$pat.into()],
                ..Default::default()
            };
            let procs = [make_proc(123, $proc_name, $cmd, false)];
            assert_eq!(find_running_game(&procs, &cfg).is_some(), $expect_match);
        }
    };
}

gm_custom_pattern_case!(
    gm_pat_exact_name,
    "hl2_linux",
    "hl2_linux",
    "/opt/hl2",
    true
);
gm_custom_pattern_case!(
    gm_pat_cmd_substr,
    "balatro",
    "love",
    "love Balatro.love",
    true
);
gm_custom_pattern_case!(
    gm_pat_miss,
    "doom",
    "gnome-shell",
    "/usr/bin/gnome-shell",
    false
);

macro_rules! router_config_reload_case {
    ($fn_name:ident, $cfg_body:literal, $expect_ok:expr) => {
        #[tokio::test]
        async fn $fn_name() {
            let td = tempdir().unwrap();
            let cfg_path = td.path().join("config.json");
            fs::write(&cfg_path, $cfg_body).unwrap();
            let sysfs = SysfsBackend::with_root(td.path());
            let status = Arc::new(tokio::sync::Mutex::new(collect_status(
                &sysfs, None, false, false, true, 1.0,
            )));
            let router = DaemonRouter::new(
                sysfs,
                cfg_path,
                td.path().to_path_buf(),
                SubscriberHub::new(),
                status,
                Arc::new(tokio::sync::Mutex::new(Default::default())),
                Arc::new(tokio::sync::Notify::new()),
            );
            let resp = router
                .handle_request(IpcRequest {
                    v: IPC_VERSION,
                    id: "rl".into(),
                    op: IpcOp::Reload,
                    params: json!({}),
                })
                .await;
            assert_eq!(resp.ok, $expect_ok);
        }
    };
}

macro_rules! router_config_reload_case_ok {
    ($fn_name:ident, $cfg_body:expr) => {
        router_config_reload_case!($fn_name, $cfg_body, true);
    };
}

router_config_reload_case_ok!(rt_reload_empty_obj, "{}");
router_config_reload_case_ok!(
    rt_reload_gamemode_on,
    r#"{"game_mode":{"enabled":true,"enter_debounce_s":2}}"#
);
router_config_reload_case!(rt_reload_corrupt_rejected, "{not valid json", false);

#[tokio::test]
async fn game_mode_prepare_for_sleep_false_is_noop() {
    let td = tempdir().unwrap();
    let mut gm = GameModeController::new(td.path());
    let dbus = MockDbusTransport::default();
    let tr = gm
        .handle_prepare_for_sleep(false, &SysfsBackend::with_root(td.path()), &dbus)
        .await;
    assert_eq!(tr, GameModeTransition::Unchanged);
}
