// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use asusius_core::config::EffectsConfig;
use asusius_core::ipc::{IpcEvent, IpcEventKind, IpcResponse, CLIENT_CHANNEL_CAP, MAX_CLIENT_LINE};
use asusius_core::models::{KbdEffect, Profile};
use asusius_core::scenarios::{builtin_scenarios, GameModeConfig, ScenarioSnapshot};
use asusius_sys::dbus::{DbusTransport, MockDbusTransport};
use asusius_sys::nvml::{NvmlProvider, NvmlSnapshot};
use asusius_sys::procs::ProcEntry;
use asusius_sys::sysfs::SysfsBackend;
use asusiusd::analytics_sampler::AnalyticsSampler;
use asusiusd::game_mode::{has_no_new_privs_from_text, GameModeController, GameModeTransition};
use asusiusd::ipc_server::{
    bind_locked_ipc_socket, read_bounded_line, verify_peer_uid, SubscriberHub,
};
use asusiusd::rgb::{blend_rgb, evaluate_effect_rgb, hsv_to_rgb, parse_param_rgb, RgbRunner};
use asusiusd::scheduler::UpdateScheduler;
use asusiusd::{collect_status, run_daemon, DaemonStatus, StatusTracker};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn setup_fake_sys(root: &Path) {
    mk(root, "sys/firmware/acpi/platform_profile", "balanced\n");
    mk(
        root,
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance\n",
    );
    mk(
        root,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "80\n",
    );
    mk(root, "sys/class/power_supply/BAT0/capacity", "82\n");
    mk(root, "sys/class/power_supply/BAT0/status", "Discharging\n");
    mk(root, "sys/class/power_supply/BAT0/power_now", "11500000\n");
    mk(
        root,
        "sys/class/power_supply/BAT0/energy_full",
        "81000000\n",
    );
    mk(
        root,
        "sys/class/power_supply/BAT0/energy_full_design",
        "90000000\n",
    );
    mk(root, "sys/class/leds/asus::kbd_backlight/brightness", "2\n");
    mk(
        root,
        "sys/class/leds/asus::kbd_backlight/max_brightness",
        "3\n",
    );
    mk(root, "sys/bus/pci/devices/0000:01:00.0/class", "0x030200\n");
    mk(root, "sys/bus/pci/devices/0000:01:00.0/vendor", "0x10de\n");
    mk(
        root,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "suspended\n",
    );
}

#[tokio::test]
async fn ipc_bind_acquires_flock_before_removing_stale_socket_and_sets_0600() {
    let td = tempdir().unwrap();
    let rt = td.path().join("rt");
    let lock = rt.join("daemon.lock");
    let sock = rt.join("ipc.sock");
    fs::create_dir_all(&rt).unwrap();
    fs::write(&sock, "stale-placeholder").unwrap();

    // First holder binds cleanly
    let (_lf1, _l1) = bind_locked_ipc_socket(&rt, &lock, &sock).unwrap();
    let meta = fs::symlink_metadata(&sock).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let rt_meta = fs::symlink_metadata(&rt).unwrap();
    assert_eq!(rt_meta.permissions().mode() & 0o777, 0o700);

    // Second contender MUST fail flock BEFORE touching the live socket
    let err = bind_locked_ipc_socket(&rt, &lock, &sock);
    assert!(err.is_err());
    assert!(sock.exists(), "contender must never unlink live socket");
}

#[tokio::test]
async fn ipc_peer_uid_matches_self_and_bounded_line_rejects_oversized() {
    let td = tempdir().unwrap();
    let p = td.path().join("t.sock");
    let listener = UnixListener::bind(&p).unwrap();
    let client_fut = UnixStream::connect(&p);
    let accept_fut = listener.accept();
    let (c_res, a_res) = tokio::join!(client_fut, accept_fut);
    let mut client = c_res.unwrap();
    let (srv, _) = a_res.unwrap();
    assert!(verify_peer_uid(&srv));

    let big = vec![b'a'; MAX_CLIENT_LINE + 10];
    client.write_all(&big).await.unwrap();
    client.shutdown().await.unwrap();
    let mut rdr = BufReader::new(srv);
    let res = read_bounded_line(&mut rdr, MAX_CLIENT_LINE).await;
    assert!(res.is_err());
}

#[tokio::test]
async fn subscriber_hub_evicts_slow_readers_above_64_cap() {
    let hub = SubscriberHub::new();
    let _slow_rx = hub.subscribe().await;
    let mut fast_rx = hub.subscribe().await;
    assert_eq!(hub.active_count().await, 2);

    for i in 0..(CLIENT_CHANNEL_CAP + 5) {
        let _ = fast_rx.try_recv();
        hub.broadcast(&IpcEvent::new(
            IpcEventKind::StateUpdated,
            i as f64,
            json!({"seq": i}),
        ))
        .await;
    }
    assert_eq!(
        hub.active_count().await,
        1,
        "slow reader exceeding 64-event cap must be evicted"
    );
}

#[tokio::test]
async fn daemon_end_to_end_ipc_ops_and_status_file_lifecycle() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let cfg_dir = td.path().join("cfg");
    let rt_dir = td.path().join("rt");
    let st_dir = td.path().join("st");
    setup_fake_sys(&sys_dir);
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&st_dir).unwrap();
    let cfg_path = cfg_dir.join("config.json");
    fs::write(&cfg_path, "{}").unwrap();

    let (sd_tx, sd_rx) = watch::channel(false);
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let rt_c = rt_dir.clone();
    let st_c = st_dir.clone();
    let cfg_c = cfg_path.clone();
    let handle = tokio::spawn(async move {
        run_daemon(sysfs, &cfg_c, &rt_c, &st_c, Some(sd_rx))
            .await
            .unwrap();
    });

    // Wait for ipc.sock
    let sock_path = rt_dir.join("ipc.sock");
    for _ in 0..40 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(sock_path.exists());

    let stream = UnixStream::connect(&sock_path).await.unwrap();
    let (rh, mut wh) = stream.into_split();
    let mut lines = BufReader::new(rh);

    // Ping
    wh.write_all(b"{\"v\":1,\"id\":\"1\",\"op\":\"ping\",\"params\":{}}\n")
        .await
        .unwrap();
    let mut buf = String::new();
    lines.read_line(&mut buf).await.unwrap();
    let r1: IpcResponse = serde_json::from_str(&buf).unwrap();
    assert!(r1.ok);

    // Subscribe + SetProfile -> receives response & pushed event
    wh.write_all(b"{\"v\":1,\"id\":\"2\",\"op\":\"subscribe\",\"params\":{}}\n")
        .await
        .unwrap();
    buf.clear();
    lines.read_line(&mut buf).await.unwrap();
    assert!(serde_json::from_str::<IpcResponse>(&buf).unwrap().ok);

    wh.write_all(
        b"{\"v\":1,\"id\":\"3\",\"op\":\"set_profile\",\"params\":{\"profile\":\"quiet\"}}\n",
    )
    .await
    .unwrap();
    buf.clear();
    lines.read_line(&mut buf).await.unwrap();
    let v_msg: Value = serde_json::from_str(&buf).unwrap();
    assert_eq!(v_msg["v"], 1);

    // Shutdown cleanly
    let _ = sd_tx.send(true);
    handle.await.unwrap();

    let st_raw = fs::read_to_string(rt_dir.join("status.json")).unwrap();
    let st: DaemonStatus = serde_json::from_str(&st_raw).unwrap();
    assert!(!st.running);
}

#[test]
fn status_tracker_writes_on_transition_skips_unchanged_until_heartbeat() {
    let td = tempdir().unwrap();
    let path = td.path().join("status.json");
    let mut tracker = StatusTracker::new(path.clone(), 15.0);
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
    assert!(tracker.maybe_write(&st, false));
    st.updated_ts = 101.0;
    assert!(!tracker.maybe_write(&st, false));
    st.profile = Some("quiet".into());
    st.updated_ts = 102.0;
    assert!(tracker.maybe_write(&st, false));
    st.updated_ts = 120.0;
    assert!(tracker.maybe_write(&st, false));
}

#[tokio::test]
async fn game_mode_debounce_snapshot_restore_sleep_and_crash_recovery() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    setup_fake_sys(&sys_dir);
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let dbus = MockDbusTransport::default();
    let scens = builtin_scenarios();
    let cfg = GameModeConfig {
        enabled: true,
        scenario_id: "docked-max".into(),
        enter_debounce_s: 4,
        exit_debounce_s: 4,
        require_ac: false,
        custom_process_names: vec!["cyberpunk2077".into()],
        per_game_scenarios: BTreeMap::new(),
    };

    let game_proc = ProcEntry {
        pid: 4242,
        ppid: 1,
        start: 100,
        name: "gamescope".into(),
        cmdline: "gamescope -W 2560".into(),
        uid: Some(1000),
        state: 'S',
        threads: 4,
        cpu_pct: 50.0,
        rss_bytes: 100_000,
        swap_bytes: None,
        io_read_bytes: None,
        io_write_bytes: None,
        app: None,
        unit: None,
        kthread: false,
        ..Default::default()
    };

    let mut gm = GameModeController::new(&st_dir);
    // T=10 -> starts debounce, not active yet
    let t1 = gm
        .step(
            &cfg,
            &scens,
            std::slice::from_ref(&game_proc),
            &sysfs,
            &dbus,
            10.0,
        )
        .await;
    assert_eq!(t1, GameModeTransition::Unchanged);
    assert!(!gm.is_active());

    // T=15 (>= 4s debounce) -> activates docked-max and snapshots balanced
    let t2 = gm
        .step(
            &cfg,
            &scens,
            std::slice::from_ref(&game_proc),
            &sysfs,
            &dbus,
            15.0,
        )
        .await;
    assert_eq!(t2, GameModeTransition::Activated("docked-max".into()));
    assert!(gm.is_active());
    assert!(gm.snapshot_path().exists());
    assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Performance);

    // PrepareForSleep(true) restores previous balanced profile immediately
    let ts = gm.handle_prepare_for_sleep(true, &sysfs, &dbus).await;
    assert_eq!(ts, GameModeTransition::Restored("docked-max".into()));
    assert!(!gm.is_active());
    assert!(!gm.snapshot_path().exists());
    assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Balanced);

    // Simulated crash leftover snapshot recovers on new startup
    let snap = ScenarioSnapshot {
        version: ScenarioSnapshot::VERSION,
        scenario_id: "docked-max".into(),
        source: "game_mode".into(),
        owner: Some(asusius_core::ScenarioOwner::GameMode),
        activated_ts: 99,
        pid: Some(4242),
        prev_profile: Some(Profile::Quiet),
        prev_cpu_epp: None,
        prev_turbo_boost: None,
        prev_ppt_limits: BTreeMap::new(),
        prev_kbd_brightness: Some(1),
        prev_charge_limit: Some(80),
        ..Default::default()
    };
    dbus.set_profile(Profile::Performance).await.unwrap();
    fs::create_dir_all(&st_dir).unwrap();
    fs::write(gm.snapshot_path(), serde_json::to_string(&snap).unwrap()).unwrap();
    let mut gm2 = GameModeController::new(&st_dir);
    let rec = gm2.recover_on_startup(&sysfs, &dbus).await;
    assert_eq!(rec, GameModeTransition::RecoveredCrash("docked-max".into()));
    assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Quiet);
    assert!(!gm2.snapshot_path().exists());
}

#[tokio::test]
async fn game_mode_per_game_override_beats_reaper_wrapper_and_restores() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    setup_fake_sys(&sys_dir);
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let dbus = MockDbusTransport::default();
    let scens = builtin_scenarios();
    let mut per_game = BTreeMap::new();
    per_game.insert("balatro.exe".into(), "quiet-study".into());
    let cfg = GameModeConfig {
        enabled: true,
        scenario_id: "docked-max".into(),
        enter_debounce_s: 0,
        exit_debounce_s: 0,
        require_ac: false,
        custom_process_names: Vec::new(),
        per_game_scenarios: per_game,
    };

    // Wrapper `reaper` appears before `Balatro.exe`, yet per-game match must win.
    let procs = [
        ProcEntry {
            pid: 100,
            ppid: 1,
            start: 10,
            name: "reaper".into(),
            cmdline: "/home/user/.local/share/Steam/ubuntu12_32/reaper SteamLaunch".into(),
            uid: Some(1000),
            state: 'S',
            threads: 1,
            kthread: false,
            ..Default::default()
        },
        ProcEntry {
            pid: 101,
            ppid: 100,
            start: 11,
            name: "Balatro.exe".into(),
            cmdline: "Z:\\steamapps\\common\\Balatro\\Balatro.exe".into(),
            uid: Some(1000),
            state: 'S',
            threads: 2,
            kthread: false,
            ..Default::default()
        },
    ];

    let mut gm = GameModeController::new(&st_dir);
    let tr = gm.step(&cfg, &scens, &procs, &sysfs, &dbus, 10.0).await;
    assert_eq!(tr, GameModeTransition::Activated("quiet-study".into()));
    assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Quiet);

    let tr_exit = gm.step(&cfg, &scens, &[], &sysfs, &dbus, 12.0).await;
    assert_eq!(tr_exit, GameModeTransition::Restored("quiet-study".into()));
    assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Balanced);
}

struct CountingNvml(AtomicUsize);
impl NvmlProvider for CountingNvml {
    fn query_active(&self, _pci_addr: &str) -> Option<NvmlSnapshot> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Some(NvmlSnapshot {
            power_w: Some(18.0),
            ..Default::default()
        })
    }
}

#[test]
fn analytics_sampler_strict_d3cold_never_calls_nvml_when_suspended() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    setup_fake_sys(&sys_dir);
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let nvml = CountingNvml(AtomicUsize::new(0));
    let mut sampler = AnalyticsSampler::new(&st_dir).with_interval(10.0);

    let s = sampler
        .maybe_sample(&sysfs, &nvml, Some("quiet-study"), 100.0)
        .unwrap();
    assert!(!s.dgpu_active);
    assert_eq!(nvml.0.load(Ordering::Relaxed), 0);

    // Rate limited before 10s
    assert!(sampler.maybe_sample(&sysfs, &nvml, None, 105.0).is_none());

    // Now wake dGPU -> NVML allowed once
    mk(
        &sys_dir,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "active\n",
    );
    let s2 = sampler.maybe_sample(&sysfs, &nvml, None, 120.0).unwrap();
    assert!(s2.dgpu_active);
    assert_eq!(nvml.0.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn rgb_runner_frames_rate_limit_and_recovery_journal() {
    let td = tempdir().unwrap();
    let st_dir = td.path().join("st");
    let dbus = MockDbusTransport::default();
    let mut cfg = EffectsConfig {
        active: Some("breathe".into()),
        max_write_hz: 10.0,
        ..Default::default()
    };
    cfg.params.insert("colour1".into(), json!([255, 0, 0]));
    cfg.params.insert("colour2".into(), json!("#0000ff"));

    let mut runner = RgbRunner::new(&st_dir);
    let c1 = runner.step(&cfg, &dbus, 1.0).await;
    assert!(c1.is_some());
    assert!(runner.journal_path().exists());
    // Too soon (< 100 ms for 10 Hz) -> skipped
    assert!(runner.step(&cfg, &dbus, 1.05).await.is_none());
    runner.shutdown_clean();
    assert!(!runner.journal_path().exists());

    // Dirty crash recovery
    runner.mark_started(
        "rainbow",
        Some(KbdEffect {
            mode: 0,
            zone: 0,
            colour1: [10, 20, 30],
            colour2: [0, 0, 0],
            speed: 1,
            direction: 0,
        }),
    );
    let runner2 = RgbRunner::new(&st_dir);
    assert!(runner2.recover_if_dirty(&dbus).await);
    assert!(!runner2.journal_path().exists());

    assert_eq!(blend_rgb([0, 0, 0], [100, 200, 250], 0.5), [50, 100, 125]);
    assert_eq!(hsv_to_rgb(0.0, 1.0, 1.0), [255, 0, 0]);
    assert_eq!(
        parse_param_rgb(Some(&json!("#112233")), [0, 0, 0]),
        [0x11, 0x22, 0x33]
    );
    let _ = evaluate_effect_rgb(&cfg, 0.5);
}

#[test]
fn no_new_privs_parser_and_scheduler_checks() {
    assert!(has_no_new_privs_from_text(
        "Name:\tasusiusd\nNoNewPrivs:\t1\n"
    ));
    assert!(!has_no_new_privs_from_text(
        "Name:\tasusiusd\nNoNewPrivs:\t0\n"
    ));

    let td = tempdir().unwrap();
    let mut sched = UpdateScheduler::load(td.path());
    let mut cfg = asusius_core::config::UpdatesConfig::default();
    assert!(sched.is_due(&cfg, 1000.0, false));
    assert!(!sched.is_due(&cfg, 1000.0, true));
    sched.record_run(1000.0, false);
    assert!(!sched.is_due(&cfg, 1060.0, false));
    assert!(sched.is_due(&cfg, 1000.0 + 7.0 * 3600.0, false));
    cfg.enabled = false;
    assert!(!sched.is_due(&cfg, 999999.0, false));

    let s = collect_status(
        &SysfsBackend::with_root(td.path()),
        None,
        false,
        false,
        true,
        1.0,
    );
    assert!(s.running);
}

macro_rules! daemon_version_status_case {
    ($fn_name:ident, $running:expr, $scen:expr) => {
        #[test]
        fn $fn_name() {
            let td = tempdir().unwrap();
            let sysfs = SysfsBackend::with_root(td.path());
            let st = collect_status(&sysfs, $scen, $scen.is_some(), false, $running, 1234.0);
            assert_eq!(st.version, asusiusd::VERSION);
            assert_eq!(st.running, $running);
            assert_eq!(st.game_mode_active, $scen.is_some());
        }
    };
}

daemon_version_status_case!(dv_1, true, None::<&str>);
daemon_version_status_case!(dv_2, false, None::<&str>);
daemon_version_status_case!(dv_3, true, Some("quiet-study"));
daemon_version_status_case!(dv_4, true, Some("docked-max"));
daemon_version_status_case!(dv_5, false, Some("balanced"));

#[test]
fn scheduler_ignores_corrupt_state_file_and_starts_fresh() {
    let td = tempdir().unwrap();
    fs::write(td.path().join("updates-schedule.json"), "{broken json").unwrap();
    let sch = UpdateScheduler::load(td.path());
    assert_eq!(sch.state().last_check_ts, 0.0);
    assert!(!sch.state().last_skipped_metered);
}

#[test]
fn rgb_runner_handles_corrupt_journal_gracefully() {
    let td = tempdir().unwrap();
    let r = RgbRunner::new(td.path());
    fs::create_dir_all(td.path()).unwrap();
    fs::write(r.journal_path(), "{corrupt").unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let recovered = rt.block_on(r.recover_if_dirty(&MockDbusTransport::default()));
    assert!(!recovered);
    assert!(!r.journal_path().exists());
}

macro_rules! gm_no_match_sys_daemons {
    ($fn_name:ident, $proc:literal) => {
        #[test]
        fn $fn_name() {
            let cfg = GameModeConfig::default();
            let procs = [asusius_sys::procs::ProcEntry {
                pid: 2,
                ppid: 1,
                start: 1,
                name: $proc.into(),
                cmdline: $proc.into(),
                uid: Some(0),
                state: 'S',
                threads: 1,
                cpu_pct: 0.0,
                rss_bytes: 100,
                swap_bytes: None,
                io_read_bytes: None,
                io_write_bytes: None,
                app: None,
                unit: None,
                kthread: false,
                ..Default::default()
            }];
            assert!(asusiusd::game_mode::find_running_game(&procs, &cfg).is_none());
        }
    };
}

gm_no_match_sys_daemons!(gm_ign_systemd, "systemd-journald");
gm_no_match_sys_daemons!(gm_ign_dbus, "dbus-daemon");
gm_no_match_sys_daemons!(gm_ign_nm, "NetworkManager");
gm_no_match_sys_daemons!(gm_ign_pipewire, "pipewire");
gm_no_match_sys_daemons!(gm_ign_gnome_shell, "gnome-shell");

#[test]
fn fd_free_dgpu_sm_and_analytics_never_open_nvml_session() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    setup_fake_sys(&sys_dir);
    mk(
        &sys_dir,
        "sys/bus/pci/devices/0000:01:00.0/power/runtime_status",
        "active\n",
    );
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let mut sm = asusius_sys::nvml::DgpuStateMachine::new_fd_free(false);
    let mut sampler = AnalyticsSampler::new(&st_dir).with_interval(10.0);
    let s = sampler
        .maybe_sample_with_sm(&sysfs, &mut sm, None, 100.0)
        .unwrap();
    assert!(s.dgpu_active);
    assert!(!sm.is_session_open());
}

#[test]
fn static_rgb_effects_schedule_zero_idle_timer_wakeups() {
    let mut cfg = EffectsConfig {
        active: Some("profile".into()),
        ..Default::default()
    };
    assert_eq!(asusiusd::rgb_timer_interval(&cfg, false), None);

    cfg.active = Some("static".into());
    assert_eq!(asusiusd::rgb_timer_interval(&cfg, false), None);

    cfg.active = Some("night".into());
    assert_eq!(asusiusd::rgb_timer_interval(&cfg, false), None);

    cfg.active = Some("accent".into());
    assert_eq!(asusiusd::rgb_timer_interval(&cfg, false), None);

    // Flash on static profile uses a fast cadence (<= 60ms) so flashes never stall after frame 0.
    assert!(asusiusd::rgb_timer_interval(&cfg, true).unwrap() <= Duration::from_millis(60));
    cfg.active = Some("profile".into());
    assert!(asusiusd::rgb_timer_interval(&cfg, true).unwrap() <= Duration::from_millis(60));
    cfg.active = Some("breathe".into());
    assert!(asusiusd::rgb_timer_interval(&cfg, false).is_some());
}

#[test]
fn idle_house_interval_backs_off_when_game_mode_and_rules_are_idle() {
    let mut cfg = asusius_core::config::AppConfig::default();
    cfg.game_mode.enabled = false;
    cfg.automation.enabled = false;
    let eng = asusiusd::automation_engine::AutomationEngine::default();
    assert_eq!(
        asusiusd::idle_house_interval(&cfg, &eng),
        Duration::from_secs(10)
    );

    cfg.game_mode.enabled = true;
    assert_eq!(
        asusiusd::idle_house_interval(&cfg, &eng),
        Duration::from_secs(1)
    );
}

#[tokio::test]
async fn a1_manual_preset_survives_idle_ticks_ac_change_game_exit_sleep_and_restart() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    setup_fake_sys(&sys_dir);
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let dbus = MockDbusTransport::default();
    let scens = builtin_scenarios();
    let quiet_study = scens
        .iter()
        .find(|s| s.id == "quiet-study")
        .unwrap()
        .clone();
    let docked_max = scens.iter().find(|s| s.id == "docked-max").unwrap().clone();

    let mut gm = GameModeController::new(&st_dir);
    let tr = gm
        .apply_manual_scenario(&quiet_study, &sysfs, &dbus, 100.0)
        .await;
    assert_eq!(tr, GameModeTransition::Activated("quiet-study".into()));
    assert_eq!(gm.active_owner(), Some(asusius_core::ScenarioOwner::Manual));
    assert!(!gm.is_game_mode_active());
    assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Quiet);
    assert_eq!(dbus.get_battery_threshold().await.unwrap(), 80);

    // 1) Survives idle ticks even when game_mode.enabled == false
    let mut gm_cfg = GameModeConfig::default();
    for t in [105.0, 115.0, 125.0] {
        let step_tr = gm.step(&gm_cfg, &scens, &[], &sysfs, &dbus, t).await;
        assert_eq!(step_tr, GameModeTransition::Unchanged);
        assert_eq!(gm.active_scenario_id(), Some("quiet-study"));
        assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Quiet);
    }

    // 2) Survives AC -> battery transition even with require_ac = true
    gm_cfg.enabled = true;
    gm_cfg.require_ac = true;
    mk(&sys_dir, "sys/class/power_supply/AC0/online", "0\n");
    let step_bat = gm.step(&gm_cfg, &scens, &[], &sysfs, &dbus, 130.0).await;
    assert_eq!(step_bat, GameModeTransition::Unchanged);
    assert_eq!(gm.active_scenario_id(), Some("quiet-study"));

    // 3) Survives a game starting and then exiting (GameMode must not overwrite or revert Manual)
    mk(&sys_dir, "sys/class/power_supply/AC0/online", "1\n");
    gm_cfg.enter_debounce_s = 1;
    gm_cfg.exit_debounce_s = 1;
    let game_proc = asusius_sys::procs::ProcEntry {
        pid: 9999,
        name: "gamescope".into(),
        cmdline: "gamescope -f".into(),
        ..Default::default()
    };
    assert_eq!(
        gm.step(
            &gm_cfg,
            &scens,
            std::slice::from_ref(&game_proc),
            &sysfs,
            &dbus,
            135.0
        )
        .await,
        GameModeTransition::Unchanged
    );
    assert_eq!(
        gm.step(
            &gm_cfg,
            &scens,
            std::slice::from_ref(&game_proc),
            &sysfs,
            &dbus,
            138.0
        )
        .await,
        GameModeTransition::Unchanged
    );
    assert_eq!(
        gm.step(&gm_cfg, &scens, &[], &sysfs, &dbus, 145.0).await,
        GameModeTransition::Unchanged
    );
    assert_eq!(gm.active_scenario_id(), Some("quiet-study"));
    assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Quiet);

    // 4) Survives suspend and daemon shutdown/restart
    assert_eq!(
        gm.handle_prepare_for_sleep(true, &sysfs, &dbus).await,
        GameModeTransition::Unchanged
    );
    assert_eq!(
        gm.restore_on_shutdown(&sysfs, &dbus).await,
        GameModeTransition::Unchanged
    );
    assert!(gm.snapshot_path().exists());

    let mut gm_restarted = GameModeController::new(&st_dir);
    assert_eq!(
        gm_restarted.recover_on_startup(&sysfs, &dbus).await,
        GameModeTransition::Unchanged
    );
    assert_eq!(gm_restarted.active_scenario_id(), Some("quiet-study"));
    assert_eq!(
        gm_restarted.active_owner(),
        Some(asusius_core::ScenarioOwner::Manual)
    );

    // 5) Consecutive manual switch transitions cleanly, then explicit restore reverts to original
    assert_eq!(
        gm_restarted
            .apply_manual_scenario(&docked_max, &sysfs, &dbus, 150.0)
            .await,
        GameModeTransition::Activated("docked-max".into())
    );
    assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Performance);
    assert_eq!(
        gm_restarted.restore_manual_scenario(&sysfs, &dbus).await,
        GameModeTransition::Restored("docked-max".into())
    );
    assert!(!gm_restarted.is_active());
    assert!(!gm_restarted.snapshot_path().exists());
    assert_eq!(dbus.get_profile().await.unwrap().0, Profile::Balanced);
}

#[tokio::test]
async fn a2_scoped_snapshot_and_conflict_safe_restore_preserve_manual_edits() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    setup_fake_sys(&sys_dir);
    mk(
        &sys_dir,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "75\n",
    );
    mk(
        &sys_dir,
        "sys/class/leds/asus::kbd_backlight/brightness",
        "3\n",
    );
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let dbus = MockDbusTransport::default();
    dbus.set_battery_threshold(75).await.unwrap();
    let scens = builtin_scenarios();
    let balanced = scens.iter().find(|s| s.id == "balanced").unwrap().clone();
    let quiet_study = scens
        .iter()
        .find(|s| s.id == "quiet-study")
        .unwrap()
        .clone();

    let mut gm = GameModeController::new(&st_dir);

    // 1) Balanced leaves charge_limit and kbd_brightness unspecified -> must not snapshot them.
    gm.apply_manual_scenario(&balanced, &sysfs, &dbus, 200.0)
        .await;
    let snap_raw = fs::read_to_string(gm.snapshot_path()).unwrap();
    let snap: ScenarioSnapshot = serde_json::from_str(&snap_raw).unwrap();
    assert_eq!(snap.prev_charge_limit, None);
    assert_eq!(snap.prev_kbd_brightness, None);
    assert_eq!(snap.applied_charge_limit, None);

    // User sets charge threshold to 90% while Balanced is active, then restores Balanced.
    sysfs.set_battery_threshold(90).unwrap();
    dbus.set_battery_threshold(90).await.unwrap();
    gm.restore_manual_scenario(&sysfs, &dbus).await;
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 90);
    assert_eq!(dbus.get_battery_threshold().await.unwrap(), 90);

    // 2) Quiet Study sets charge_limit=80 and kbd_brightness=1. User edits charge_limit to 90.
    // Restore must restore profile & kbd_brightness, keep 90%, and report a conflict.
    sysfs.set_battery_threshold(75).unwrap();
    dbus.set_battery_threshold(75).await.unwrap();
    gm.apply_manual_scenario(&quiet_study, &sysfs, &dbus, 210.0)
        .await;
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Quiet);
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 80);
    assert_eq!(sysfs.get_kbd_brightness().unwrap().0, 1);

    sysfs.set_battery_threshold(90).unwrap();
    gm.restore_manual_scenario(&sysfs, &dbus).await;
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Balanced);
    assert_eq!(sysfs.get_kbd_brightness().unwrap().0, 3);
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 90);
    let rep = gm.last_restore_report().unwrap();
    assert!(rep.restored_fields.contains(&"profile".to_string()));
    assert!(rep.restored_fields.contains(&"kbd_brightness".to_string()));
    assert_eq!(rep.conflicts.len(), 1);
    assert_eq!(rep.conflicts[0].field, "charge_limit");
    assert_eq!(rep.conflicts[0].previous, "75");
    assert_eq!(rep.conflicts[0].expected_applied, "80");
    assert_eq!(rep.conflicts[0].observed_current, "90");
}

struct PartialFailDbus {
    inner: MockDbusTransport,
    fail_charge: std::sync::atomic::AtomicBool,
}

impl asusius_sys::dbus::DbusTransport for PartialFailDbus {
    fn name_has_owner<'a>(
        &'a self,
        name: &'a str,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<bool>> {
        self.inner.name_has_owner(name)
    }
    fn get_profile<'a>(
        &'a self,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<(Profile, String)>> {
        self.inner.get_profile()
    }
    fn set_profile<'a>(
        &'a self,
        profile: Profile,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<String>> {
        self.inner.set_profile(profile)
    }
    fn get_battery_threshold<'a>(
        &'a self,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<i64>> {
        self.inner.get_battery_threshold()
    }
    fn set_battery_threshold<'a>(
        &'a self,
        percent: i64,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
        if self.fail_charge.load(std::sync::atomic::Ordering::SeqCst) {
            return Box::pin(async {
                Err(asusius_core::AsusiusError::Backend(
                    "simulated battery write failure".into(),
                ))
            });
        }
        self.inner.set_battery_threshold(percent)
    }
    fn get_gpu_status<'a>(
        &'a self,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<asusius_core::GpuStatus>> {
        self.inner.get_gpu_status()
    }
    fn set_gpu_mode<'a>(
        &'a self,
        mode: asusius_core::GpuMode,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<asusius_core::GpuAction>> {
        self.inner.set_gpu_mode(mode)
    }
    fn get_kbd_rgb<'a>(
        &'a self,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<asusius_core::models::KbdRgbState>>
    {
        self.inner.get_kbd_rgb()
    }
    fn set_kbd_effect<'a>(
        &'a self,
        effect: &'a asusius_core::KbdEffect,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
        self.inner.set_kbd_effect(effect)
    }
    fn get_kbd_brightness<'a>(
        &'a self,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<(u32, u32)>> {
        self.inner.get_kbd_brightness()
    }
    fn set_kbd_brightness<'a>(
        &'a self,
        level: u32,
    ) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<()>> {
        self.inner.set_kbd_brightness(level)
    }
    fn is_metered<'a>(&'a self) -> asusius_sys::dbus::BoxFuture<'a, asusius_core::Result<bool>> {
        self.inner.is_metered()
    }
}

#[tokio::test]
async fn a3_mandatory_snapshot_prereq_and_retryable_partial_restore() {
    use std::os::unix::fs::PermissionsExt;

    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    setup_fake_sys(&sys_dir);
    mk(
        &sys_dir,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "75\n",
    );
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let dbus = PartialFailDbus {
        inner: MockDbusTransport::default(),
        fail_charge: std::sync::atomic::AtomicBool::new(false),
    };
    dbus.set_battery_threshold(75).await.unwrap();
    let scens = builtin_scenarios();
    let quiet_study = scens
        .iter()
        .find(|s| s.id == "quiet-study")
        .unwrap()
        .clone();

    // 1) Unusable state directory -> manual apply fails before ANY hardware mutation.
    let blocked_state = td.path().join("not-a-dir");
    fs::write(&blocked_state, "block").unwrap();
    let mut gm_blocked = GameModeController::new(&blocked_state);
    let tr = gm_blocked
        .apply_manual_scenario(&quiet_study, &sysfs, &dbus, 100.0)
        .await;
    match tr {
        GameModeTransition::Failed(msg) => {
            assert!(msg.contains("Nothing changed"), "unexpected msg: {msg}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Balanced);
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 75);
    assert!(!gm_blocked.is_active());

    // 2) Partial restore failure keeps unresolved fields retryable on disk.
    let st_dir = td.path().join("st");
    let mut gm = GameModeController::new(&st_dir);
    assert_eq!(
        gm.apply_manual_scenario(&quiet_study, &sysfs, &dbus, 200.0)
            .await,
        GameModeTransition::Activated("quiet-study".into())
    );
    let thr_path = sys_dir.join("sys/class/power_supply/BAT0/charge_control_end_threshold");
    fs::set_permissions(&thr_path, fs::Permissions::from_mode(0o444)).unwrap();
    dbus.fail_charge
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let fail_tr = gm.restore_manual_scenario(&sysfs, &dbus).await;
    assert!(matches!(fail_tr, GameModeTransition::Failed(_)));
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Balanced);
    assert!(gm.snapshot_path().exists());
    let rem: ScenarioSnapshot =
        serde_json::from_str(&fs::read_to_string(gm.snapshot_path()).unwrap()).unwrap();
    assert_eq!(rem.prev_profile, None);
    assert_eq!(rem.prev_charge_limit, Some(75));

    // Retry succeeds once writable.
    fs::set_permissions(&thr_path, fs::Permissions::from_mode(0o644)).unwrap();
    dbus.fail_charge
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        gm.restore_manual_scenario(&sysfs, &dbus).await,
        GameModeTransition::Restored("quiet-study".into())
    );
    assert!(!gm.snapshot_path().exists());
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 75);
}

#[tokio::test]
async fn a4_unavailable_bus_keeps_pending_restore_until_backend_reconnects() {
    use std::os::unix::fs::PermissionsExt;

    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    setup_fake_sys(&sys_dir);
    mk(
        &sys_dir,
        "sys/firmware/acpi/platform_profile",
        "performance\n",
    );
    // Make sysfs read-only so real sysfs fallback fails while D-Bus is unavailable.
    let prof_path = sys_dir.join("sys/firmware/acpi/platform_profile");
    fs::set_permissions(&prof_path, fs::Permissions::from_mode(0o444)).unwrap();
    let sysfs = SysfsBackend::with_root(&sys_dir);

    let snap = ScenarioSnapshot {
        version: ScenarioSnapshot::VERSION,
        scenario_id: "docked-max".into(),
        source: "game_mode".into(),
        owner: Some(asusius_core::ScenarioOwner::GameMode),
        activated_ts: 500,
        pid: Some(1234),
        prev_profile: Some(Profile::Quiet),
        applied_profile: Some(Profile::Performance),
        ..Default::default()
    };
    fs::create_dir_all(&st_dir).unwrap();
    let mut gm = GameModeController::new(&st_dir);
    asusius_core::config::save_recovery_snapshot(gm.snapshot_path(), &snap).unwrap();

    // 1) UnavailableDbusTransport must never fake success or clear active-scenario.json.
    let unavail = asusius_sys::dbus::UnavailableDbusTransport::new("bus offline");
    assert!(unavail.set_profile(Profile::Quiet).await.is_err());
    let first = gm.recover_on_startup(&sysfs, &unavail).await;
    assert!(matches!(first, GameModeTransition::Failed(_)));
    assert!(gm.has_pending_recovery());
    assert!(gm.snapshot_path().exists());
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Performance);

    // 2) Once bus reconnects (and/or sysfs is restored via bus), pending recovery succeeds and clears file.
    fs::set_permissions(&prof_path, fs::Permissions::from_mode(0o644)).unwrap();
    let reconnected = MockDbusTransport::default();
    reconnected.set_profile(Profile::Performance).await.unwrap();
    let second = gm
        .step(
            &GameModeConfig::default(),
            &[],
            &[],
            &sysfs,
            &reconnected,
            510.0,
        )
        .await;
    assert_eq!(
        second,
        GameModeTransition::RecoveredCrash("docked-max".into())
    );
    assert!(!gm.has_pending_recovery());
    assert!(!gm.snapshot_path().exists());
    assert_eq!(reconnected.get_profile().await.unwrap().0, Profile::Quiet);
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Quiet);
}

#[tokio::test]
async fn a5_daemon_apply_plan_marks_actual_capabilities_and_unapplied_fan_preset() {
    use asusius_core::ScenarioFieldStatus;

    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    setup_fake_sys(&sys_dir);
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let dbus = MockDbusTransport::default();
    let quiet = builtin_scenarios()
        .into_iter()
        .find(|s| s.id == "quiet-study")
        .unwrap();

    let mut gm = GameModeController::new(&st_dir);
    assert_eq!(
        gm.apply_manual_scenario(&quiet, &sysfs, &dbus, 300.0).await,
        GameModeTransition::Activated("quiet-study".into())
    );
    let plan = gm.last_apply_plan().expect("last_apply_plan recorded");
    assert_eq!(plan.scenario_id, "quiet-study");
    let prof_step = plan.steps.iter().find(|s| s.field == "profile").unwrap();
    assert_eq!(prof_step.status, ScenarioFieldStatus::Applied);
    let fan_step = plan
        .steps
        .iter()
        .find(|s| s.field == "fan_curve_preset")
        .unwrap();
    assert_eq!(fan_step.status, ScenarioFieldStatus::Unavailable);
    let summary = plan.summary_line();
    assert!(summary.contains("Quiet profile set."), "{summary}");
    assert!(summary.contains("Fan preset unavailable."), "{summary}");
}

#[test]
fn c8_sampler_marks_unknown_ac_and_requires_d3cold_for_sleeping_dgpu() {
    use asusius_core::analytics::DgpuEvidence;
    use asusius_sys::nvml::DgpuStateMachine;
    use asusiusd::analytics_sampler::AnalyticsSampler;

    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    fs::create_dir_all(&st_dir).unwrap();

    // Unreadable AC -> on_ac_unknown = true; D3hot -> DgpuEvidence::Unknown
    let dgpu_dir = sys_dir.join("sys/bus/pci/devices/0000:01:00.0");
    fs::create_dir_all(dgpu_dir.join("power")).unwrap();
    fs::write(dgpu_dir.join("vendor"), "0x10de\n").unwrap();
    fs::write(dgpu_dir.join("class"), "0x030000\n").unwrap();
    fs::write(dgpu_dir.join("power/runtime_status"), "suspended\n").unwrap();
    fs::write(dgpu_dir.join("power_state"), "D3hot\n").unwrap();

    let bat = sys_dir.join("sys/class/power_supply/BAT0");
    fs::create_dir_all(&bat).unwrap();
    fs::write(bat.join("type"), "Battery\n").unwrap();
    fs::write(bat.join("capacity"), "75\n").unwrap();
    fs::write(bat.join("power_now"), "12000000\n").unwrap();

    let sysfs = SysfsBackend::with_root(&sys_dir);
    let mut sampler = AnalyticsSampler::new(&st_dir).with_interval(1.0);
    let mut sm = DgpuStateMachine::new();

    let s1 = sampler
        .maybe_sample_with_sm(&sysfs, &mut sm, None, 100.0)
        .unwrap();
    assert!(s1.on_ac_unknown);
    assert_eq!(s1.dgpu_evidence, DgpuEvidence::Unknown);

    // Confirmed Discharging + D3cold -> on_ac_unknown = false, ConfirmedD3Cold
    fs::write(bat.join("status"), "Discharging\n").unwrap();
    fs::write(dgpu_dir.join("power_state"), "D3cold\n").unwrap();
    let s2 = sampler
        .maybe_sample_with_sm(&sysfs, &mut sm, None, 200.0)
        .unwrap();
    assert!(!s2.on_ac_unknown);
    assert!(!s2.on_ac);
    assert_eq!(s2.dgpu_evidence, DgpuEvidence::ConfirmedD3Cold);

    // Active runtime_status -> DgpuEvidence::Active
    fs::write(dgpu_dir.join("power/runtime_status"), "active\n").unwrap();
    fs::write(dgpu_dir.join("power_state"), "D0\n").unwrap();
    let s3 = sampler
        .maybe_sample_with_sm(&sysfs, &mut sm, None, 300.0)
        .unwrap();
    assert!(!s3.on_ac_unknown);
    assert!(s3.dgpu_active);
    assert_eq!(s3.dgpu_evidence, DgpuEvidence::Active);
}

struct DummyIpcHandler;

impl asusiusd::ipc_server::IpcCommandHandler for DummyIpcHandler {
    fn handle_request<'a>(
        &'a self,
        req: asusius_core::ipc::IpcRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = asusius_core::ipc::IpcResponse> + Send + 'a>,
    > {
        Box::pin(async move {
            asusius_core::ipc::IpcResponse::ok(req.id, json!({"op": format!("{:?}", req.op)}))
        })
    }
}

#[tokio::test]
async fn d2_fragmented_request_interleaved_with_broadcast_preserves_prefix() {
    use asusius_core::ipc::{IpcEvent, IpcEventKind};
    use asusiusd::ipc_server::{serve_client, SubscriberHub};
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let (srv_stream, cli_stream) = UnixStream::pair().unwrap();
    let hub = SubscriberHub::new();
    let hub_srv = hub.clone();
    let srv_task = tokio::spawn(async move {
        serve_client(srv_stream, hub_srv, Arc::new(DummyIpcHandler)).await;
    });

    let (r, mut w) = cli_stream.into_split();
    let mut reader = BufReader::new(r);
    let mut line = String::new();

    w.write_all(b"{\"v\":1,\"id\":\"sub1\",\"op\":\"subscribe\",\"params\":{}}\n")
        .await
        .unwrap();
    w.flush().await.unwrap();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.contains("subscribed"), "{line}");

    // Send fragmented request prefix without newline, wait for server to consume prefix.
    w.write_all(b"{\"v\":1,\"id\":\"frag1\",").await.unwrap();
    w.flush().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // Broadcast an event while read_bounded_line_into is mid-frame in tokio::select!
    hub.broadcast(&IpcEvent::new(
        IpcEventKind::StateUpdated,
        1.0,
        json!({"n": 1}),
    ))
    .await;
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.contains("state_updated"), "{line}");

    // Now send remaining suffix + newline: prefix must NOT be lost!
    w.write_all(b"\"op\":\"status\",\"params\":{}}\n")
        .await
        .unwrap();
    w.flush().await.unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let resp: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(resp["id"], "frag1");
    assert_eq!(resp["ok"], true);

    drop(w);
    let _ = srv_task.await;
}

#[tokio::test]
async fn d2_lagged_subscriber_receives_lag_notice_and_clean_disconnect() {
    use asusius_core::ipc::{IpcEvent, IpcEventKind, CLIENT_CHANNEL_CAP};
    use asusiusd::ipc_server::{serve_client, SubscriberHub};
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let (srv_stream, cli_stream) = UnixStream::pair().unwrap();
    let hub = SubscriberHub::new();
    let hub_srv = hub.clone();
    let srv_task = tokio::spawn(async move {
        serve_client(srv_stream, hub_srv, Arc::new(DummyIpcHandler)).await;
    });

    let (r, mut w) = cli_stream.into_split();
    let mut reader = BufReader::new(r);
    let mut line = String::new();

    w.write_all(b"{\"v\":1,\"id\":\"sub1\",\"op\":\"subscribe\",\"params\":{}}\n")
        .await
        .unwrap();
    w.flush().await.unwrap();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.contains("subscribed"), "{line}");

    // Overflow CLIENT_CHANNEL_CAP in one tight loop so hub evicts this subscriber.
    for i in 0..(CLIENT_CHANNEL_CAP + 8) {
        hub.broadcast(&IpcEvent::new(
            IpcEventKind::StateUpdated,
            i as f64,
            json!({"i": i}),
        ))
        .await;
    }
    assert_eq!(hub.active_count().await, 0);

    // Resume reading: client must receive queued events, subscription_lagged notice, then EOF.
    let mut saw_lag = false;
    let mut saw_eof = false;
    for _ in 0..(CLIENT_CHANNEL_CAP + 16) {
        line.clear();
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            reader.read_line(&mut line),
        )
        .await
        .expect("lagged client must not hang after channel closes")
        .unwrap();
        if n == 0 {
            saw_eof = true;
            break;
        }
        if line.contains("subscription_lagged") {
            let ev: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(ev["data"]["resync_required"], true);
            saw_lag = true;
        }
    }
    assert!(
        saw_lag,
        "lagged subscriber must observe subscription_lagged"
    );
    assert!(
        saw_eof,
        "lagged subscriber must observe explicit EOF disconnect"
    );

    drop(w);
    let _ = srv_task.await;
}

#[test]
fn should_wake_on_legacy_hadess_ppd_and_status_tracker_tracks_rgb_changes() {
    assert!(asusiusd::should_wake_on_props_changed(
        "net.hadess.PowerProfiles",
        ["ActiveProfile"]
    ));

    let td = tempdir().unwrap();
    let path = td.path().join("status.json");
    let mut tracker = StatusTracker::new(path, 30.0);
    let mut st = DaemonStatus {
        running: true,
        pid: 1,
        version: asusiusd::VERSION.to_string(),
        profile: Some("balanced".into()),
        effects: asusiusd::rgb::EffectsStatus {
            running: true,
            effect: Some("profile".into()),
            rgb: Some("#ffffff".into()),
            ..Default::default()
        },
        updated_ts: 100.0,
        ..Default::default()
    };
    assert!(tracker.maybe_write(&st, false));
    st.updated_ts = 100.1;
    st.effects.rgb = Some("#2f6fdf".into());
    assert!(
        tracker.maybe_write(&st, false),
        "profile RGB colour change must flush status.json immediately"
    );

    // Animated effect RGB-only change is throttled to >=1s.
    st.effects.effect = Some("rainbow".into());
    st.updated_ts = 100.2;
    assert!(tracker.maybe_write(&st, false));
    st.effects.rgb = Some("#ff0000".into());
    st.updated_ts = 100.5;
    assert!(!tracker.maybe_write(&st, false));
    st.updated_ts = 101.3;
    assert!(tracker.maybe_write(&st, false));
}
