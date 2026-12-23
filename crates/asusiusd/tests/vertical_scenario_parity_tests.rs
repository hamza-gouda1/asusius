// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::path::Path;
use std::time::Duration;

use asusius_core::ipc::{IpcOp, IpcRequest, IpcResponse, IPC_VERSION};
use asusius_core::models::Profile;
use asusius_core::scenarios::{builtin_scenarios, GameModeConfig, ScenarioOwner, ScenarioSnapshot};
use asusius_sys::dbus::{DbusTransport, MockDbusTransport};
use asusius_sys::sysfs::SysfsBackend;
use asusiusd::game_mode::{GameModeController, GameModeTransition};
use asusiusd::{run_daemon, DaemonStatus};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::watch;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn setup_fx608jhr_fake_sys(root: &Path) {
    mk(root, "sys/firmware/acpi/platform_profile", "balanced\n");
    mk(
        root,
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance\n",
    );
    mk(
        root,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "75\n",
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
    mk(root, "sys/class/leds/asus::kbd_backlight/brightness", "3\n");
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

async fn send_ipc(sock_path: &Path, op: IpcOp, params: Value) -> IpcResponse {
    let stream = UnixStream::connect(sock_path).await.unwrap();
    let (rh, mut wh) = stream.into_split();
    let mut lines = BufReader::new(rh);
    let req = IpcRequest {
        v: IPC_VERSION,
        id: "vertical-1".into(),
        op,
        params,
    };
    let mut raw = serde_json::to_string(&req).unwrap();
    raw.push('\n');
    wh.write_all(raw.as_bytes()).await.unwrap();
    let mut resp_line = String::new();
    lines.read_line(&mut resp_line).await.unwrap();
    serde_json::from_str(&resp_line).unwrap()
}

async fn wait_for_status(sock_path: &Path, pred: impl Fn(&DaemonStatus) -> bool) -> DaemonStatus {
    for _ in 0..40 {
        let resp = send_ipc(sock_path, IpcOp::Status, json!({})).await;
        assert!(resp.ok, "status failed: {:?}", resp.error);
        let st: DaemonStatus = serde_json::from_value(resp.data.unwrap()).unwrap();
        if pred(&st) {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let resp = send_ipc(sock_path, IpcOp::Status, json!({})).await;
    serde_json::from_value(resp.data.unwrap()).unwrap()
}

#[tokio::test]
async fn vertical_daemon_ipc_quiet_study_survives_idle_ticks_and_restores_conflict_safely() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let cfg_dir = td.path().join("cfg");
    let rt_dir = td.path().join("rt");
    let st_dir = td.path().join("st");
    setup_fx608jhr_fake_sys(&sys_dir);
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&st_dir).unwrap();
    let cfg_path = cfg_dir.join("config.json");
    fs::write(&cfg_path, r#"{"game_mode":{"enabled":false}}"#).unwrap();

    let (sd_tx, sd_rx) = watch::channel(false);
    let sysfs = SysfsBackend::with_root(&sys_dir);
    let rt_c = rt_dir.clone();
    let st_c = st_dir.clone();
    let cfg_c = cfg_path.clone();
    let handle = tokio::spawn(async move {
        run_daemon(sysfs.clone(), &cfg_c, &rt_c, &st_c, Some(sd_rx))
            .await
            .unwrap();
    });

    let sock_path = rt_dir.join("ipc.sock");
    for _ in 0..40 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(sock_path.exists(), "daemon IPC socket did not appear");

    // 1) Apply manual Quiet Study over Unix IPC.
    {
        let stream = UnixStream::connect(&sock_path).await.unwrap();
        let (rh, mut wh) = stream.into_split();
        let mut lines = BufReader::new(rh);
        let req = serde_json::json!({
            "v": IPC_VERSION,
            "id": "apply-1",
            "op": "apply_scenario",
            "params": { "id": "quiet-study" }
        });
        wh.write_all(format!("{req}\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        lines.read_line(&mut line).await.unwrap();
        let resp: IpcResponse = serde_json::from_str(&line).unwrap();
        assert!(resp.ok, "apply_scenario failed: {:?}", resp.error);
        let res = resp.data.unwrap();
        assert_eq!(res["scenario"], "quiet-study");
        assert_eq!(res["owner"], "manual");
        // Drop first IPC client here to verify state outlives client disconnect.
    }

    let check_sys = SysfsBackend::with_root(&sys_dir);
    assert_eq!(check_sys.get_profile().unwrap(), Profile::Quiet);
    assert_eq!(check_sys.get_battery_threshold().unwrap(), 80);
    assert_eq!(check_sys.get_kbd_brightness().unwrap().0, 1);

    let st = wait_for_status(&sock_path, |s| {
        s.active_scenario.as_deref() == Some("quiet-study")
    })
    .await;
    assert_eq!(st.active_scenario.as_deref(), Some("quiet-study"));
    assert_eq!(st.active_scenario_owner, Some(ScenarioOwner::Manual));
    assert!(!st.game_mode_active);

    let snap_path = st_dir.join("active-scenario.json");
    let snap: ScenarioSnapshot =
        serde_json::from_str(&fs::read_to_string(&snap_path).unwrap()).unwrap();
    assert_eq!(snap.effective_owner(), ScenarioOwner::Manual);
    assert_eq!(snap.prev_profile, Some(Profile::Balanced));
    assert_eq!(snap.applied_profile, Some(Profile::Quiet));
    assert_eq!(snap.prev_charge_limit, Some(75));
    assert_eq!(snap.applied_charge_limit, Some(80));
    assert_eq!(snap.prev_kbd_brightness, Some(3));
    assert_eq!(snap.applied_kbd_brightness, Some(1));

    // 2) Verify manual preset survives idle ticks with game_mode disabled.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let st_after_idle = send_ipc(&sock_path, IpcOp::Status, json!({})).await;
    let st_idle: DaemonStatus = serde_json::from_value(st_after_idle.data.unwrap()).unwrap();
    assert_eq!(st_idle.active_scenario.as_deref(), Some("quiet-study"));
    assert_eq!(st_idle.active_scenario_owner, Some(ScenarioOwner::Manual));

    // Also run 2 direct GameModeController ticks with detection disabled to verify A1 parity.
    {
        let gm_dir = td.path().join("gm_parity");
        let gm_sys_dir = td.path().join("gm_sys");
        setup_fx608jhr_fake_sys(&gm_sys_dir);
        let gm_sys = SysfsBackend::with_root(&gm_sys_dir);
        let gm_dbus = MockDbusTransport::default();
        gm_dbus.set_battery_threshold(75).await.unwrap();
        let scens = builtin_scenarios();
        let quiet = scens
            .iter()
            .find(|s| s.id == "quiet-study")
            .unwrap()
            .clone();
        let mut gm = GameModeController::new(&gm_dir);
        assert_eq!(
            gm.apply_manual_scenario(&quiet, &gm_sys, &gm_dbus, 100.0)
                .await,
            GameModeTransition::Activated("quiet-study".into())
        );
        let disabled_cfg = GameModeConfig::default();
        for ts in [105.0, 112.0] {
            assert_eq!(
                gm.step(&disabled_cfg, &scens, &[], &gm_sys, &gm_dbus, ts)
                    .await,
                GameModeTransition::Unchanged
            );
        }
        assert_eq!(gm.active_scenario_id(), Some("quiet-study"));
    }

    // 3) Manual sysfs edit to 90%, then fresh IPC connection sends RestoreScenario.
    check_sys.set_battery_threshold(90).unwrap();

    let restore_resp = send_ipc(&sock_path, IpcOp::RestoreScenario, json!({})).await;
    assert!(
        restore_resp.ok,
        "restore_scenario failed: {:?}",
        restore_resp.error
    );
    let r_val = restore_resp.data.unwrap();
    assert_eq!(r_val["restored"], "quiet-study");
    assert_eq!(r_val["conflicts"][0]["field"], "charge_limit");
    assert_eq!(r_val["conflicts"][0]["previous"], "75");
    assert_eq!(r_val["conflicts"][0]["expected_applied"], "80");
    assert_eq!(r_val["conflicts"][0]["observed_current"], "90");

    assert_eq!(check_sys.get_profile().unwrap(), Profile::Balanced);
    assert_eq!(check_sys.get_kbd_brightness().unwrap().0, 3);
    assert_eq!(check_sys.get_battery_threshold().unwrap(), 90);
    assert!(
        !snap_path.exists(),
        "active-scenario.json must be removed once non-conflicting fields restore"
    );

    let cleared = wait_for_status(&sock_path, |s| s.active_scenario.is_none()).await;
    assert_eq!(cleared.active_scenario, None);
    assert_eq!(cleared.active_scenario_owner, None);

    let _ = sd_tx.send(true);
    handle.await.unwrap();
}

#[tokio::test]
async fn manual_scenario_reconciles_when_profile_changes_externally() {
    let td = tempdir().unwrap();
    let sys_dir = td.path().join("sys");
    let st_dir = td.path().join("st");
    setup_fx608jhr_fake_sys(&sys_dir);
    fs::create_dir_all(&st_dir).unwrap();

    let sysfs = SysfsBackend::with_root(&sys_dir);
    let dbus = MockDbusTransport::default();
    let quiet = builtin_scenarios()
        .into_iter()
        .find(|s| s.id == "quiet-study")
        .unwrap();

    let mut gm = GameModeController::new(&st_dir);
    assert_eq!(
        gm.apply_manual_scenario(&quiet, &sysfs, &dbus, 100.0).await,
        GameModeTransition::Activated("quiet-study".into())
    );
    assert_eq!(gm.active_scenario_id(), Some("quiet-study"));
    assert!(st_dir.join("active-scenario.json").exists());

    // Matching profile keeps manual scenario active.
    assert_eq!(gm.reconcile_external_profile(Some(Profile::Quiet)), None);
    assert_eq!(gm.active_scenario_id(), Some("quiet-study"));

    // Diverging profile clears stale manual scenario and removes active-scenario.json.
    assert_eq!(
        gm.reconcile_external_profile(Some(Profile::Balanced))
            .as_deref(),
        Some("quiet-study")
    );
    assert_eq!(gm.active_scenario_id(), None);
    assert!(!st_dir.join("active-scenario.json").exists());

    // Startup recovery also clears a stale manual snapshot whose applied_profile disagrees with sysfs.
    assert_eq!(
        gm.apply_manual_scenario(&quiet, &sysfs, &dbus, 200.0).await,
        GameModeTransition::Activated("quiet-study".into())
    );
    sysfs.set_profile(Profile::Balanced).unwrap();
    let mut gm2 = GameModeController::new(&st_dir);
    let _ = gm2.recover_on_startup(&sysfs, &dbus).await;
    assert_eq!(gm2.active_scenario_id(), None);
    assert!(!st_dir.join("active-scenario.json").exists());
}
