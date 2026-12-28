// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};

use asusius_cli::mcp_server::McpServer;
use asusius_cli::{run_with_sysfs, Cli};
use asusius_core::config::{
    hardware_state_path, one_shot_charge_path, save_hardware_state, save_one_shot_charge_state,
    HardwareState, OneShotChargeState,
};
use asusius_core::mcp::{AccessLevel, AgentAccess, StandingGrant};
use asusius_core::models::Profile;
use asusius_sys::sysfs::SysfsBackend;
use clap::Parser;
use serde_json::{json, Value};
use tempfile::tempdir;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvGuard {
    fn new(keys: &[&'static str]) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = keys.iter().map(|&k| (k, std::env::var_os(k))).collect();
        Self { _lock: lock, saved }
    }

    fn set(&self, key: &str, val: impl AsRef<std::ffi::OsStr>) {
        std::env::set_var(key, val);
    }

    fn remove(&self, key: &str) {
        std::env::remove_var(key);
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, v) in self.saved.drain(..) {
            match v {
                Some(old) => std::env::set_var(k, old),
                None => std::env::remove_var(k),
            }
        }
    }
}

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn setup_fake_sysfs(root: &Path) {
    mk(root, "sys/firmware/acpi/platform_profile", "balanced\n");
    mk(
        root,
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance\n",
    );
    mk(root, "sys/class/power_supply/BAT0/type", "Battery\n");
    mk(
        root,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "80\n",
    );
    mk(
        root,
        "sys/class/firmware-attributes/asus-armoury/attributes/boot_sound/type",
        "enumeration\n",
    );
    mk(
        root,
        "sys/class/firmware-attributes/asus-armoury/attributes/boot_sound/possible_values",
        "0;1\n",
    );
    mk(
        root,
        "sys/class/firmware-attributes/asus-armoury/attributes/boot_sound/current_value",
        "1\n",
    );
    mk(root, "sys/class/leds/asus::kbd_backlight/brightness", "2\n");
    mk(
        root,
        "sys/class/leds/asus::kbd_backlight/max_brightness",
        "3\n",
    );
    mk(
        root,
        "sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
        "1 0 158 42 71 1\n",
    );
    mk(
        root,
        "sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
        "1 1 1 1 1\n",
    );
}

fn seed_user_state(xdg_state_home: &Path) -> (Vec<u8>, Vec<u8>) {
    let st_dir = xdg_state_home.join("asusius");
    fs::create_dir_all(&st_dir).unwrap();
    let initial_hw = HardwareState {
        version: 1,
        profile: Some(Profile::Balanced),
        battery_limit: Some(80),
        kbd_brightness: Some(2),
        kbd_rgb_mode: Some("1 0 158 42 71 1".into()),
        kbd_rgb_state: Some("1 1 1 1 1".into()),
        updated_ts: 1_700_000_000,
        ..Default::default()
    };
    save_hardware_state(&st_dir, &initial_hw).unwrap();

    let initial_oneshot = OneShotChargeState {
        version: 1,
        restore_limit: 80,
        started_ts: 1_700_000_000,
        saw_hundred: false,
    };
    save_one_shot_charge_state(&st_dir, &initial_oneshot).unwrap();

    (
        fs::read(hardware_state_path(&st_dir)).unwrap(),
        fs::read(one_shot_charge_path(&st_dir)).unwrap(),
    )
}

fn seed_mcp_access(cfg_dir: &Path) {
    fs::create_dir_all(cfg_dir).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let acc = AgentAccess {
        enabled: true,
        level: AccessLevel::ControlBasic,
        standing_grant: Some(StandingGrant {
            level: AccessLevel::ControlBasic,
            granted_at: now - 10.0,
            expires_at: now + 3600.0,
        }),
        ..Default::default()
    };
    acc.save(&cfg_dir.join("agent.json")).unwrap();
}

fn mcp_init_and_call(srv: &mut McpServer, id: u64, name: &str, arguments: Value) -> Value {
    let init = srv
        .handle(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "state-iso-test", "version": "1.0"}
            }
        }))
        .unwrap();
    assert!(init.get("result").is_some(), "init failed: {init}");
    srv.handle(json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments}
    }))
    .unwrap()
}

#[test]
fn fake_sysfs_root_mutations_leave_xdg_hardware_state_and_one_shot_untouched() {
    let td = tempdir().unwrap();
    let fake_sys = td.path().join("fake_sys");
    let xdg_state = td.path().join("xdg_state");
    let xdg_cfg = td.path().join("xdg_cfg");
    setup_fake_sysfs(&fake_sys);
    fs::create_dir_all(&xdg_cfg).unwrap();
    let (orig_hw_bytes, orig_oneshot_bytes) = seed_user_state(&xdg_state);

    let env_g = EnvGuard::new(&[
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "ASUSIUS_STATE_DIR",
        "ASUSIUS_FAKE_ROOT",
        "ASUSIUS_FAKE_WORLD",
    ]);
    env_g.set("XDG_STATE_HOME", &xdg_state);
    env_g.set("XDG_CONFIG_HOME", &xdg_cfg);
    env_g.remove("ASUSIUS_STATE_DIR");
    env_g.remove("ASUSIUS_FAKE_ROOT");
    env_g.remove("ASUSIUS_FAKE_WORLD");

    let sysfs = SysfsBackend::with_root(&fake_sys);

    let cases: &[&[&str]] = &[
        &["asusius", "--json", "battery", "limit", "40"],
        &["asusius", "--json", "profile", "set", "quiet"],
        &["asusius", "--json", "attr", "set", "boot_sound", "0"],
        &["asusius", "--json", "kbd", "brightness", "1"],
        &[
            "asusius", "--json", "kbd", "hw", "static", "--colour", "#9e2a47",
        ],
        &["asusius", "--json", "kbd", "power", "--sleep", "false"],
    ];
    for argv in cases {
        let cli = Cli::try_parse_from(*argv).unwrap();
        let (code, out) = run_with_sysfs(cli, sysfs.clone());
        assert_eq!(code, 0, "cmd {argv:?} failed: {out}");
    }

    // Fake sysfs tree itself must reflect the requested writes.
    assert_eq!(sysfs.get_battery_threshold().unwrap(), 40);
    assert_eq!(sysfs.get_profile().unwrap(), Profile::Quiet);
    assert_eq!(sysfs.get_armoury_attr_i64("boot_sound"), Some(0));
    assert_eq!(sysfs.get_kbd_brightness().unwrap().0, 1);

    // User's XDG state files must remain byte-for-byte unchanged.
    let st_dir = xdg_state.join("asusius");
    assert_eq!(
        fs::read(hardware_state_path(&st_dir)).unwrap(),
        orig_hw_bytes,
        "hardware-state.json was poisoned by fake --sysfs-root CLI mutations"
    );
    assert_eq!(
        fs::read(one_shot_charge_path(&st_dir)).unwrap(),
        orig_oneshot_bytes,
        "one-shot-charge.json was poisoned by fake --sysfs-root battery limit mutation"
    );
}

#[test]
fn fake_world_env_and_mcp_server_never_mutate_xdg_hardware_state() {
    let td = tempdir().unwrap();
    let fake_sys = td.path().join("fake_sys");
    let xdg_state = td.path().join("xdg_state");
    let xdg_cfg = td.path().join("xdg_cfg");
    let isolated_st = td.path().join("isolated_st");
    setup_fake_sysfs(&fake_sys);
    fs::create_dir_all(&isolated_st).unwrap();
    seed_mcp_access(&xdg_cfg.join("asusius"));
    let (orig_hw_bytes, orig_oneshot_bytes) = seed_user_state(&xdg_state);

    let env_g = EnvGuard::new(&[
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "ASUSIUS_STATE_DIR",
        "ASUSIUS_FAKE_ROOT",
        "ASUSIUS_FAKE_WORLD",
    ]);
    env_g.set("XDG_STATE_HOME", &xdg_state);
    env_g.set("XDG_CONFIG_HOME", &xdg_cfg);
    env_g.remove("ASUSIUS_STATE_DIR");
    env_g.remove("ASUSIUS_FAKE_ROOT");
    env_g.remove("ASUSIUS_FAKE_WORLD");

    // 1. Subprocess with ASUSIUS_FAKE_ROOT must not poison XDG_STATE_HOME.
    let out = Command::new(env!("CARGO_BIN_EXE_asusius"))
        .args(["--json", "battery", "limit", "40"])
        .env("ASUSIUS_FAKE_ROOT", &fake_sys)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env_remove("ASUSIUS_STATE_DIR")
        .env_remove("ASUSIUS_FAKE_WORLD")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "subprocess failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let st_dir = xdg_state.join("asusius");
    assert_eq!(
        fs::read(hardware_state_path(&st_dir)).unwrap(),
        orig_hw_bytes,
        "ASUSIUS_FAKE_ROOT subprocess poisoned hardware-state.json"
    );
    assert_eq!(
        fs::read(one_shot_charge_path(&st_dir)).unwrap(),
        orig_oneshot_bytes,
        "ASUSIUS_FAKE_ROOT subprocess poisoned one-shot-charge.json"
    );

    // 2. McpServer::new against fake sysfs root must not poison XDG_STATE_HOME.
    let sysfs = SysfsBackend::with_root(&fake_sys);
    let mut srv = McpServer::new(sysfs.clone());
    let r1 = mcp_init_and_call(
        &mut srv,
        1,
        "set_charge_limit",
        json!({"percent": 40, "dry_run": false}),
    );
    assert_eq!(r1["result"]["isError"], false, "{r1}");
    let r2 = mcp_init_and_call(
        &mut srv,
        2,
        "set_platform_profile",
        json!({"profile": "quiet", "dry_run": false}),
    );
    assert_eq!(r2["result"]["isError"], false, "{r2}");
    assert_eq!(
        fs::read(hardware_state_path(&st_dir)).unwrap(),
        orig_hw_bytes,
        "McpServer::new with fake sysfs root poisoned hardware-state.json"
    );
    assert_eq!(
        fs::read(one_shot_charge_path(&st_dir)).unwrap(),
        orig_oneshot_bytes,
        "McpServer::new with fake sysfs root poisoned one-shot-charge.json"
    );

    // 3. McpServer::with_dirs passing user's real state_dir() must not poison it.
    let mut srv_same = McpServer::with_dirs(sysfs.clone(), &xdg_cfg.join("asusius"), &st_dir);
    let r3 = mcp_init_and_call(
        &mut srv_same,
        3,
        "set_charge_limit",
        json!({"percent": 60, "dry_run": false}),
    );
    assert_eq!(r3["result"]["isError"], false, "{r3}");
    assert_eq!(
        fs::read(hardware_state_path(&st_dir)).unwrap(),
        orig_hw_bytes,
        "McpServer::with_dirs targeting user state_dir() poisoned hardware-state.json"
    );

    // 4. McpServer::with_dirs with ASUSIUS_FAKE_WORLD=1 must not create/modify even isolated state.
    env_g.set("ASUSIUS_FAKE_WORLD", "1");
    let mut srv_fw = McpServer::with_dirs(sysfs, &xdg_cfg.join("asusius"), &isolated_st);
    let r4 = mcp_init_and_call(
        &mut srv_fw,
        4,
        "set_charge_limit",
        json!({"percent": 50, "dry_run": false}),
    );
    assert_eq!(r4["result"]["isError"], false, "{r4}");
    assert!(
        !hardware_state_path(&isolated_st).exists(),
        "ASUSIUS_FAKE_WORLD=1 must suppress hardware-state.json writes in McpServer"
    );
}
