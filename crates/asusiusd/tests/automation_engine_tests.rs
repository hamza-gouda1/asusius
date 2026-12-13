// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use asusius_core::automation::{parse_rules_from_values, AutomationRule};
use asusius_core::ipc::{IpcOp, IpcRequest, IPC_VERSION};
use asusius_core::models::Profile;
use asusius_core::AsusiusError;
use asusius_sys::sysfs::SysfsBackend;
use asusiusd::automation_engine::{
    dry_run_rule, evaluate_rules, AutomationEngine, AutomationSink, SinkFuture, WorldState,
};
use asusiusd::ipc_server::{IpcCommandHandler, SubscriberHub};
use asusiusd::{collect_status, DaemonRouter};
use serde_json::{json, Value};
use tempfile::tempdir;

struct MemorySink {
    state: Mutex<BTreeMap<String, Value>>,
    calls: Mutex<Vec<(String, Value, bool)>>,
}

impl MemorySink {
    fn new(initial: BTreeMap<String, Value>) -> Self {
        Self {
            state: Mutex::new(initial),
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl AutomationSink for MemorySink {
    fn read<'a>(&'a self, key: &'a str) -> SinkFuture<'a, asusius_core::Result<Value>> {
        Box::pin(async move {
            self.state
                .lock()
                .unwrap()
                .get(key)
                .cloned()
                .ok_or_else(|| AsusiusError::BackendUnavailable(format!("missing {key}")))
        })
    }

    fn apply<'a>(
        &'a self,
        key: &'a str,
        value: &'a Value,
        dry_run: bool,
    ) -> SinkFuture<'a, asusius_core::Result<String>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((key.to_string(), value.clone(), dry_run));
            if !dry_run {
                self.state
                    .lock()
                    .unwrap()
                    .insert(key.to_string(), value.clone());
            }
            Ok(format!("{key} -> {value}"))
        })
    }
}

#[tokio::test]
async fn automation_engine_debounce_hysteresis_priority_and_restore() {
    let raw_rules = vec![
        json!({
            "id": "bat-low",
            "name": "Low battery quiet",
            "enabled": true,
            "priority": 10,
            "debounce_s": 2,
            "restore": true,
            "trigger": { "type": "battery", "below": 25, "hysteresis": 5 },
            "actions": [
                { "type": "profile", "value": "quiet" },
                { "type": "panel_overdrive", "value": false }
            ]
        }),
        json!({
            "id": "steam-app",
            "name": "Steam perf",
            "enabled": true,
            "priority": 5,
            "debounce_s": 0,
            "restore": true,
            "trigger": { "type": "app", "names": ["com.valvesoftware.Steam"] },
            "actions": [{ "type": "profile", "value": "performance" }]
        }),
        json!({
            "id": "night-sched",
            "name": "Overnight",
            "enabled": true,
            "priority": 1,
            "debounce_s": 0,
            "restore": false,
            "trigger": { "type": "schedule", "days": ["fri"], "start": "23:00", "end": "07:00" },
            "actions": [{ "type": "kbd_brightness", "value": 1 }]
        }),
    ];
    let rules = parse_rules_from_values(&raw_rules).unwrap();
    assert_eq!(rules.len(), 3);

    let sink = MemorySink::new(BTreeMap::from([
        ("profile".into(), json!("balanced")),
        ("panel_overdrive".into(), json!(true)),
        ("kbd_brightness".into(), json!(3)),
    ]));

    let mut eng = AutomationEngine::new(false, true);
    eng.set_rules(rules.clone());

    // Saturday 02:30 (weekday 5) overlaps overnight window started Friday 23:00; battery=20 + steam running
    let world1 = WorldState {
        now_unix_s: 1_000,
        local_minutes: 150,
        weekday: 5,
        on_ac: Some(false),
        battery: Some(20),
        apps: BTreeSet::from(["steam".into()]),
        desktop_ids: BTreeSet::new(),
        profile: Some("balanced".into()),
    };
    let s1 = eng.step(&world1, 10.0, &sink).await;
    // bat-low has debounce_s=2 so only steam-app and night-sched activate at t=10
    assert_eq!(s1.active, vec!["steam-app", "night-sched"]);
    assert_eq!(sink.read("profile").await.unwrap(), json!("performance"));
    assert_eq!(sink.read("kbd_brightness").await.unwrap(), json!(1));

    // At t=12 (debounce elapsed), bat-low wins priority over steam-app!
    let s2 = eng.step(&world1, 12.0, &sink).await;
    assert_eq!(s2.active, vec!["bat-low", "steam-app", "night-sched"]);
    assert_eq!(sink.read("profile").await.unwrap(), json!("quiet"));
    assert_eq!(sink.read("panel_overdrive").await.unwrap(), json!(false));

    // Battery rises to 27 (still < 25 + 5 hysteresis), so bat-low stays active
    let world_hyst = WorldState {
        battery: Some(27),
        ..world1.clone()
    };
    let s3 = eng.step(&world_hyst, 14.0, &sink).await;
    assert!(s3.active.contains(&"bat-low".to_string()));

    // Battery reaches 30, Steam exits, schedule exits -> bat-low/steam restore baseline; night-sched has restore=false
    let world_clear = WorldState {
        now_unix_s: 2_000,
        local_minutes: 500,
        weekday: 5,
        on_ac: Some(true),
        battery: Some(30),
        apps: BTreeSet::new(),
        desktop_ids: BTreeSet::new(),
        profile: Some("quiet".into()),
    };
    let _ = eng.step(&world_clear, 20.0, &sink).await;
    let s4 = eng.step(&world_clear, 23.0, &sink).await;
    assert!(s4.active.is_empty());
    assert_eq!(sink.read("profile").await.unwrap(), json!("balanced"));
    assert_eq!(sink.read("panel_overdrive").await.unwrap(), json!(true));
    assert_eq!(sink.read("kbd_brightness").await.unwrap(), json!(1));

    // Dry-run helpers validate evaluation & sink without mutating real state
    let eval = evaluate_rules(&rules, &world1);
    assert_eq!(eval["matched"].as_array().unwrap().len(), 3);
    let act_res = dry_run_rule(&rules[0], &sink).await;
    assert_eq!(act_res.len(), 2);
}

#[tokio::test]
async fn daemon_router_handles_dgpu_sample_scenario_restore_and_automation_dry_run() {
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
    fs::create_dir_all(root.join("sys/class/power_supply/BAT0")).unwrap();
    fs::write(root.join("sys/class/power_supply/BAT0/capacity"), "85\n").unwrap();
    fs::write(
        root.join("sys/class/power_supply/BAT0/charge_control_end_threshold"),
        "80\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("sys/class/power_supply/AC0")).unwrap();
    fs::write(root.join("sys/class/power_supply/AC0/online"), "1\n").unwrap();
    let dgpu_pci = root.join("sys/bus/pci/devices/0000:01:00.0");
    fs::create_dir_all(dgpu_pci.join("power")).unwrap();
    fs::write(dgpu_pci.join("class"), "0x030000\n").unwrap();
    fs::write(dgpu_pci.join("vendor"), "0x10de\n").unwrap();
    fs::write(dgpu_pci.join("device"), "0x2d18\n").unwrap();
    fs::write(dgpu_pci.join("uevent"), "PCI_SLOT_NAME=0000:01:00.0\n").unwrap();
    fs::write(dgpu_pci.join("power/runtime_status"), "suspended\n").unwrap();

    let st_dir = td.path().join("state");
    fs::create_dir_all(&st_dir).unwrap();
    let sysfs = SysfsBackend::with_root(&root);
    let status = Arc::new(tokio::sync::Mutex::new(collect_status(
        &sysfs, None, false, false, true, 1.0,
    )));
    let router = DaemonRouter::new(
        sysfs.clone(),
        st_dir.join("missing-cfg.json"),
        st_dir.clone(),
        SubscriberHub::new(),
        status,
        Arc::new(tokio::sync::Mutex::new(Default::default())),
        Arc::new(tokio::sync::Notify::new()),
    );

    let dgpu_resp = router
        .handle_request(IpcRequest {
            v: IPC_VERSION,
            id: "d1".into(),
            op: IpcOp::DgpuSample,
            params: json!({}),
        })
        .await;
    assert!(dgpu_resp.ok);
    assert_eq!(dgpu_resp.data.unwrap()["state_label"], "suspended");

    let apply_resp = router
        .handle_request(IpcRequest {
            v: IPC_VERSION,
            id: "s1".into(),
            op: IpcOp::ApplyScenario,
            params: json!({ "id": "quiet-study" }),
        })
        .await;
    assert!(apply_resp.ok);
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Quiet);
    assert!(st_dir.join("active-scenario.json").exists());

    let rest_resp = router
        .handle_request(IpcRequest {
            v: IPC_VERSION,
            id: "s2".into(),
            op: IpcOp::RestoreScenario,
            params: json!({}),
        })
        .await;
    assert!(rest_resp.ok);
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Balanced);
    assert!(!st_dir.join("active-scenario.json").exists());

    let dry_resp = router
        .handle_request(IpcRequest {
            v: IPC_VERSION,
            id: "a1".into(),
            op: IpcOp::AutomationDryRun,
            params: json!({
                "rule": {
                    "id": "test-ac",
                    "name": "AC test",
                    "enabled": true,
                    "trigger": { "type": "power", "source": "ac" },
                    "actions": [{ "type": "profile", "value": "performance" }]
                }
            }),
        })
        .await;
    assert!(dry_resp.ok);
    let data = dry_resp.data.unwrap();
    assert!(data["actions"][0]["ok"].as_bool().unwrap());
    let _ = AutomationRule::from_value(
        &json!({
            "id": "r1",
            "name": "r1",
            "trigger": { "type": "power", "source": "ac" },
            "actions": [{ "type": "profile", "value": "quiet" }]
        }),
        0,
    )
    .unwrap();
    let _: fn() -> Pin<Box<dyn Future<Output = ()> + Send>> = || Box::pin(async {});
}

#[tokio::test]
async fn a6_dry_run_never_populates_live_holds_and_disable_reconciles_retryably() {
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrd};

    struct FailRestoreSink {
        inner: MemorySink,
        fail_restore: AtomicBool,
    }
    impl AutomationSink for FailRestoreSink {
        fn read<'a>(&'a self, key: &'a str) -> SinkFuture<'a, asusius_core::Result<Value>> {
            self.inner.read(key)
        }
        fn apply<'a>(
            &'a self,
            key: &'a str,
            value: &'a Value,
            dry_run: bool,
        ) -> SinkFuture<'a, asusius_core::Result<String>> {
            Box::pin(async move {
                if !dry_run
                    && self.fail_restore.load(AtomicOrd::SeqCst)
                    && value == &json!("balanced")
                {
                    return Err(AsusiusError::Backend("transient restore failure".into()));
                }
                self.inner.apply(key, value, dry_run).await
            })
        }
    }

    let rules = parse_rules_from_values(&[json!({
        "id": "bat-low",
        "name": "Low battery quiet",
        "enabled": true,
        "priority": 10,
        "debounce_s": 0,
        "restore": true,
        "trigger": { "type": "battery", "below": 25, "hysteresis": 5 },
        "actions": [{ "type": "profile", "value": "quiet" }]
    })])
    .unwrap();

    let world = WorldState {
        now_unix_s: 1000,
        local_minutes: 600,
        weekday: 1,
        on_ac: Some(false),
        battery: Some(20),
        apps: BTreeSet::new(),
        desktop_ids: BTreeSet::new(),
        profile: Some("balanced".into()),
    };

    let sink = FailRestoreSink {
        inner: MemorySink::new(BTreeMap::from([("profile".into(), json!("balanced"))])),
        fail_restore: AtomicBool::new(false),
    };

    // 1) Dry-run matches -> switches to live -> reloads rules -> first real step MUST apply!
    let mut eng = AutomationEngine::new(true, false);
    eng.set_rules(rules.clone());
    let dry_res = eng.step(&world, 1.0, &sink).await;
    assert!(dry_res.holders.is_empty());
    assert_eq!(sink.read("profile").await.unwrap(), json!("balanced"));

    eng.set_dry_run(false);
    eng.set_rules(rules.clone());
    let live_res = eng.step(&world, 5.0, &sink).await;
    assert_eq!(
        live_res.holders.get("profile").map(String::as_str),
        Some("bat-low")
    );
    assert_eq!(sink.read("profile").await.unwrap(), json!("quiet"));

    let live_calls = sink
        .inner
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(k, v, dr)| k == "profile" && v == &json!("quiet") && !*dr)
        .count();
    assert_eq!(live_calls, 1, "first live apply must not be suppressed");

    // 2) Switching live -> dry-run does not discard live holds.
    eng.set_dry_run(true);
    let _ = eng.step(&world, 8.0, &sink).await;
    assert_eq!(
        eng.holders().get("profile").map(String::as_str),
        Some("bat-low")
    );

    // 3) Disabling automation reconciles held keys honoring restore, retaining failed restores for retry.
    eng.set_dry_run(false);
    sink.fail_restore.store(true, AtomicOrd::SeqCst);
    let first_rec = eng.reconcile_disabled(1010, &sink).await;
    assert_eq!(
        first_rec.holders.get("profile").map(String::as_str),
        Some("bat-low"),
        "failed restore must keep hold retryable"
    );
    assert_eq!(sink.read("profile").await.unwrap(), json!("quiet"));

    sink.fail_restore.store(false, AtomicOrd::SeqCst);
    let second_rec = eng.reconcile_disabled(1015, &sink).await;
    assert!(second_rec.holders.is_empty());
    assert_eq!(sink.read("profile").await.unwrap(), json!("balanced"));
}

#[tokio::test]
async fn a7_utf8_app_matching_logs_matched_process_and_separates_desktop_ids() {
    use asusius_core::scenarios::GameModeConfig;
    use asusius_sys::procs::ProcEntry;
    use asusiusd::automation_engine::{matched_app, truncate_utf8_bytes};
    use asusiusd::game_mode::find_running_game;

    // 1) Localized multi-byte UTF-8 name > 15 bytes truncates on char boundary without panicking.
    let utf8_name = "übungsspiel_αβγδ_launcher";
    let trunc = truncate_utf8_bytes(utf8_name, 15);
    assert!(trunc.len() <= 15);
    assert!(trunc.is_char_boundary(trunc.len()));

    // 2) Matched process vs resolved desktop ID distinction + activation log detail.
    let mut world = WorldState {
        apps: BTreeSet::from([trunc.to_string(), "steam".into()]),
        desktop_ids: BTreeSet::from(["org.kde.dolphin".into()]),
        ..Default::default()
    };
    assert_eq!(
        matched_app(&[utf8_name.into()], &world),
        Some((trunc.to_string(), false))
    );
    assert_eq!(
        matched_app(&["org.kde.dolphin.desktop".into()], &world),
        Some(("org.kde.dolphin".into(), true))
    );

    let rules = parse_rules_from_values(&[json!({
        "id": "app-utf8",
        "name": "UTF-8 Game",
        "enabled": true,
        "priority": 10,
        "debounce_s": 0,
        "restore": true,
        "trigger": { "type": "app", "names": [utf8_name] },
        "actions": [{ "type": "profile", "value": "performance" }]
    })])
    .unwrap();
    let sink = MemorySink::new(BTreeMap::from([("profile".into(), json!("balanced"))]));
    let mut eng = AutomationEngine::new(false, false);
    eng.set_rules(rules);
    world.now_unix_s = 2000;
    let res = eng.step(&world, 1.0, &sink).await;
    let act_entry = res
        .log
        .iter()
        .find(|e| e.kind == "activate")
        .expect("activate log entry");
    assert!(
        act_entry.detail.contains("matched process "),
        "unexpected log detail: {}",
        act_entry.detail
    );

    // 3) Bare Steam/steamwebhelper without a game must not trigger Game Mode; multiple matches pick first deterministic game.
    let gm_cfg = GameModeConfig::default();
    let steam_only = vec![
        ProcEntry {
            pid: 100,
            name: "steam".into(),
            cmdline: "/usr/bin/steam".into(),
            ..Default::default()
        },
        ProcEntry {
            pid: 101,
            name: "steamwebhelper".into(),
            cmdline: "/home/user/.local/share/Steam/ubuntu12_64/steamwebhelper".into(),
            ..Default::default()
        },
    ];
    assert!(find_running_game(&steam_only, &gm_cfg).is_none());

    let mut with_games = steam_only;
    with_games.push(ProcEntry {
        pid: 201,
        name: "gamescope".into(),
        cmdline: "gamescope -- ./game1".into(),
        ..Default::default()
    });
    with_games.push(ProcEntry {
        pid: 202,
        name: "Cyberpunk2077.exe".into(),
        cmdline:
            "/home/user/.local/share/Steam/steamapps/common/Cyberpunk/bin/x64/Cyberpunk2077.exe"
                .into(),
        ..Default::default()
    });
    let m = find_running_game(&with_games, &gm_cfg).expect("game match");
    assert_eq!(m.pid, 201);
    assert_eq!(m.process, "gamescope");
}
