// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;
use std::time::Duration;

use asusius_core::config::{AppConfig, EffectsConfig, EffectsNotificationsConfig};
use asusius_core::models::{KbdEffect, Profile};
use asusius_sys::dbus::{DbusTransport, MockDbusTransport};
use asusius_sys::subproc::AudioLevels;
use asusius_sys::sysfs::SysfsBackend;
use asusiusd::rgb::{
    boost_saturation, effect_max_fps, evaluate_effect_rgb_with_inputs, gradient_stops,
    is_animated_effect, param_get, RgbInputs, RgbRunner, Smoother,
};
use asusiusd::{run_daemon, ConfigWatcher, DaemonStatus};
use proptest::prelude::*;
use serde_json::json;
use tempfile::tempdir;

#[test]
fn nested_params_override_flat_defaults_and_handle_all_python_effects() {
    let mut cfg = EffectsConfig {
        active: Some("profile".into()),
        fps: 30,
        max_write_hz: 10.0,
        smoothing_s: 0.25,
        params: Default::default(),
        notifications: EffectsNotificationsConfig::default(),
    };
    cfg.params.insert(
        "profile".into(),
        json!({"quiet": "#112233", "balanced": "#ffffff", "performance": "#ee0a0a"}),
    );
    cfg.params.insert(
        "accent".into(),
        json!({"colour": "#ff007a", "follow_theme": false, "breathe": false}),
    );
    cfg.params.insert(
        "gradient".into(),
        json!({"colour1": "#102030", "colour2": "#405060", "period": 4.0, "dip": 0.0}),
    );
    cfg.params
        .insert("rainbow".into(), json!({"period": 10.0, "saturation": 0.5}));
    cfg.params.insert(
        "temperature".into(),
        json!({"source": "cpu", "low": 40, "high": 90, "cool": "#0000ff", "warm": "#00ff00", "hot": "#ff0000"}),
    );
    cfg.params.insert(
        "cpu".into(),
        json!({"low": 0, "high": 100, "idle": "#000080", "busy": "#808000", "max": "#ff0000"}),
    );
    cfg.params.insert(
        "night".into(),
        json!({"day": "#aa0000", "night": "#0022aa", "start": 21, "end": 7, "fade": 30, "level": 0.5}),
    );
    cfg.params.insert(
        "audio".into(),
        json!({"band": "bass", "base": "#000000", "peak": "#ff0000", "gain": 2.0}),
    );
    cfg.params.insert(
        "spectrum".into(),
        json!({"style": "meter", "bass": "#ff0000", "mid": "#00ff00", "treble": "#0000ff", "gain": 1.0, "floor": 0.1}),
    );
    cfg.params.insert("ambient".into(), json!({"boost": 1.5}));

    // 1. Profile
    assert_eq!(
        evaluate_effect_rgb_with_inputs(
            &cfg,
            &RgbInputs {
                profile: Some(Profile::Balanced),
                ..Default::default()
            },
            0.0,
        ),
        [255, 255, 255]
    );
    assert_eq!(
        evaluate_effect_rgb_with_inputs(
            &cfg,
            &RgbInputs {
                profile: Some(Profile::Performance),
                ..Default::default()
            },
            0.0,
        ),
        [0xee, 0x0a, 0x0a]
    );

    // 2. Accent (static vs breathe vs follow_theme)
    cfg.active = Some("accent".into());
    assert_eq!(
        evaluate_effect_rgb_with_inputs(&cfg, &RgbInputs::default(), 0.0),
        [0xff, 0x00, 0x7a]
    );
    assert!(!is_animated_effect(&cfg));
    cfg.params.get_mut("accent").unwrap()["follow_theme"] = json!(true);
    assert_eq!(
        evaluate_effect_rgb_with_inputs(
            &cfg,
            &RgbInputs {
                theme_accent: Some([12, 34, 56]),
                ..Default::default()
            },
            0.0
        ),
        [12, 34, 56]
    );

    // 3. Gradient
    cfg.active = Some("gradient".into());
    let g0 = evaluate_effect_rgb_with_inputs(&cfg, &RgbInputs::default(), 0.0);
    let g2 = evaluate_effect_rgb_with_inputs(&cfg, &RgbInputs::default(), 2.0);
    assert_eq!(g0, [0x10, 0x20, 0x30]);
    assert_eq!(g2, [0x40, 0x50, 0x60]);

    // 4. Rainbow with period + saturation
    cfg.active = Some("rainbow".into());
    let rb = evaluate_effect_rgb_with_inputs(&cfg, &RgbInputs::default(), 0.0);
    assert_eq!(rb, [255, 128, 128]); // h=0, s=0.5, v=1

    // 5. Temperature
    cfg.active = Some("temperature".into());
    assert_eq!(
        evaluate_effect_rgb_with_inputs(
            &cfg,
            &RgbInputs {
                cpu_temp_c: Some(40.0),
                gpu_temp_c: Some(90.0), // ignored because source="cpu"
                ..Default::default()
            },
            0.0
        ),
        [0, 0, 255]
    );

    // 6. CPU
    cfg.active = Some("cpu".into());
    assert_eq!(
        evaluate_effect_rgb_with_inputs(
            &cfg,
            &RgbInputs {
                cpu_load: Some(100.0),
                ..Default::default()
            },
            0.0
        ),
        [255, 0, 0]
    );

    // 7. Night (12:00 day vs 01:00 deep night wrapping midnight)
    cfg.active = Some("night".into());
    assert_eq!(
        evaluate_effect_rgb_with_inputs(
            &cfg,
            &RgbInputs {
                local_minutes_of_day: 12 * 60,
                ..Default::default()
            },
            0.0
        ),
        [0xaa, 0x00, 0x00]
    );
    assert_eq!(
        evaluate_effect_rgb_with_inputs(
            &cfg,
            &RgbInputs {
                local_minutes_of_day: 60,
                ..Default::default()
            },
            0.0
        ),
        [0, 17, 85] // #0022aa scaled by level 0.5
    );

    // 8. Audio & Spectrum
    cfg.active = Some("audio".into());
    let a = evaluate_effect_rgb_with_inputs(
        &cfg,
        &RgbInputs {
            audio: Some(AudioLevels {
                bass: 0.5,
                mid: 0.0,
                treble: 0.0,
                full: 0.5,
            }),
            ..Default::default()
        },
        0.0,
    );
    assert_eq!(a, [255, 0, 0]);

    cfg.active = Some("spectrum".into());
    let s = evaluate_effect_rgb_with_inputs(
        &cfg,
        &RgbInputs {
            audio: Some(AudioLevels {
                bass: 1.0,
                mid: 0.0,
                treble: 0.0,
                full: 1.0,
            }),
            ..Default::default()
        },
        0.0,
    );
    assert_eq!(s, [0, 0, 255]); // meter style at peak walks bass -> mid -> treble
    cfg.params.get_mut("spectrum").unwrap()["style"] = json!("bands");
    let s_bands = evaluate_effect_rgb_with_inputs(
        &cfg,
        &RgbInputs {
            audio: Some(AudioLevels {
                bass: 1.0,
                mid: 0.0,
                treble: 0.0,
                full: 1.0,
            }),
            ..Default::default()
        },
        0.0,
    );
    assert_eq!(s_bands, [255, 0, 0]);

    // 9. Ambient
    cfg.active = Some("ambient".into());
    assert_eq!(
        evaluate_effect_rgb_with_inputs(
            &cfg,
            &RgbInputs {
                ambient: Some([100, 100, 100]),
                ..Default::default()
            },
            0.0
        ),
        [100, 100, 100]
    );
    assert!(param_get(&cfg, "profile", "quiet").is_some());
}

#[test]
fn smoother_and_saturation_math() {
    let mut sm = Smoother::default();
    assert_eq!(sm.step([100, 50, 200], 0.1, 0.25), [100, 50, 200]);
    let s1 = sm.step([200, 50, 200], 0.1, 0.25);
    assert!(s1[0] > 100 && s1[0] < 200);
    assert_eq!(
        gradient_stops(&[[0, 0, 0], [100, 100, 100], [200, 200, 200]], 0.5),
        [100, 100, 100]
    );
    let sat = boost_saturation([120, 80, 80], 1.5);
    assert!(sat[0] >= 120 && sat[1] < 80);
}

#[tokio::test]
async fn runner_saves_and_restores_allmodedata0_and_pauses_on_brightness_zero() {
    let td = tempdir().unwrap();
    let dbus = MockDbusTransport::default();
    let saved_static = KbdEffect {
        mode: 0,
        zone: 0,
        colour1: [10, 20, 30],
        colour2: [0, 0, 0],
        speed: 1,
        direction: 0,
    };
    let saved_breathe = KbdEffect {
        mode: 1,
        zone: 0,
        colour1: [40, 50, 60],
        colour2: [0, 0, 0],
        speed: 1,
        direction: 0,
    };
    {
        let mut st = dbus.kbd_rgb.lock().unwrap();
        st.mode = 1;
        st.mode_data = saved_breathe.clone();
        st.builtins.insert(0, saved_static.clone());
    }

    let mut cfg = EffectsConfig {
        active: Some("profile".into()),
        ..Default::default()
    };
    cfg.params
        .insert("profile".into(), json!({"balanced": "#123456"}));
    let mut runner = RgbRunner::new(td.path());

    // First write captures static & breathe, applies balanced #123456
    let wrote = runner
        .step_with_inputs(
            &cfg,
            &dbus,
            None,
            &RgbInputs {
                profile: Some(Profile::Balanced),
                ..Default::default()
            },
            10.0,
            false,
        )
        .await;
    assert_eq!(wrote, Some([0x12, 0x34, 0x56]));
    assert!(runner.status().running);
    assert_eq!(runner.status().effect.as_deref(), Some("profile"));

    // Turning brightness to 0 skips writes and sets backlight_off=true
    dbus.set_kbd_brightness(0).await.unwrap();
    let count_before = dbus.kbd_effects.lock().unwrap().len();
    assert!(runner
        .step_with_inputs(
            &cfg,
            &dbus,
            None,
            &RgbInputs {
                profile: Some(Profile::Performance),
                ..Default::default()
            },
            13.0,
            false,
        )
        .await
        .is_none());
    assert_eq!(dbus.kbd_effects.lock().unwrap().len(), count_before);
    assert!(runner.status().backlight_off);

    // Restore brightness and turn off -> restores saved_static then saved_breathe
    dbus.set_kbd_brightness(3).await.unwrap();
    let _ = runner
        .step_with_inputs(&cfg, &dbus, None, &RgbInputs::default(), 16.0, false)
        .await;
    cfg.active = None;
    let _ = runner
        .step_with_inputs(&cfg, &dbus, None, &RgbInputs::default(), 17.0, false)
        .await;
    assert!(!runner.status().running);
    assert!(!runner.journal_path().exists());
    let effects_written = dbus.kbd_effects.lock().unwrap();
    assert_eq!(effects_written.last().unwrap(), &saved_breathe);
    assert_eq!(effects_written[effects_written.len() - 2], saved_static);
}

#[tokio::test]
async fn runner_backoff_surfaces_error_and_recover_respects_manual_hardware_override() {
    let td = tempdir().unwrap();
    let dbus = MockDbusTransport::default();
    *dbus.fail_kbd_writes.lock().unwrap() = true;

    let mut cfg = EffectsConfig {
        active: Some("accent".into()),
        ..Default::default()
    };
    cfg.params
        .insert("accent".into(), json!({"colour": "#ff0000"}));

    let mut runner = RgbRunner::new(td.path());
    assert!(runner.step(&cfg, &dbus, 10.0).await.is_none());
    assert!(runner.status().error.is_some());
    // In backoff window (t=11.0 < 12.0), skipped
    *dbus.fail_kbd_writes.lock().unwrap() = false;
    assert!(runner.step(&cfg, &dbus, 11.0).await.is_none());
    // After backoff expires, write succeeds and clears error
    assert_eq!(runner.step(&cfg, &dbus, 13.0).await, Some([255, 0, 0]));
    assert!(runner.status().error.is_none());

    // Simulate crash with journal on disk while user manually changed hardware mode to rainbow (3)
    let runner2 = RgbRunner::new(td.path());
    {
        let mut live = dbus.kbd_rgb.lock().unwrap();
        live.mode = 3;
        live.mode_data = KbdEffect {
            mode: 3,
            zone: 0,
            colour1: [1, 2, 3],
            colour2: [0, 0, 0],
            speed: 1,
            direction: 0,
        };
    }
    let before = dbus.kbd_effects.lock().unwrap().len();
    assert!(runner2.recover_if_dirty(&dbus).await);
    // Must discard journal without overwriting manual rainbow!
    assert_eq!(dbus.kbd_effects.lock().unwrap().len(), before);
}

#[tokio::test]
async fn runner_notification_flash_overrides_base_effect_temporarily() {
    let td = tempdir().unwrap();
    let dbus = MockDbusTransport::default();
    let mut cfg = EffectsConfig {
        active: None,
        notifications: EffectsNotificationsConfig {
            enabled: true,
            colour: "#00ff00".into(),
            flashes: 1,
            duration_ms: 1000,
            apps: Vec::new(),
        },
        ..Default::default()
    };
    cfg.fps = 30;
    let mut runner = RgbRunner::new(td.path());
    runner.trigger_notification_flash(&cfg, 100.0);
    let flash_rgb = runner.step(&cfg, &dbus, 100.5).await.unwrap();
    assert_eq!(flash_rgb, [0, 255, 0]);
    let after = runner.step(&cfg, &dbus, 102.0).await;
    assert!(after.is_none());
}

#[test]
fn config_watcher_reloads_valid_changes_and_preserves_prior_on_corrupt_json() {
    let td = tempdir().unwrap();
    let p = td.path().join("config.json");
    fs::write(&p, r#"{"effects":{"active":"profile"}}"#).unwrap();
    let mut cur = AppConfig::load(Some(&p)).unwrap();
    let mut w = ConfigWatcher::new(p.clone());
    assert!(w.poll_if_changed(&cur).is_none());

    // Corrupt write -> ignored cleanly without overwriting cur
    fs::write(&p, "{corrupt json!!!").unwrap();
    assert!(w.poll_if_changed(&cur).is_none());

    // Valid edit (even fast same-second size change triggers reload)
    fs::write(&p, r#"{"effects":{"active":"accent","fps":24}}"#).unwrap();
    let reloaded = w.poll_if_changed(&cur).expect("config changed");
    assert_eq!(reloaded.effects.active.as_deref(), Some("accent"));
    cur = reloaded;
    assert!(w.poll_if_changed(&cur).is_none());
}

#[tokio::test]
async fn daemon_reloads_on_config_change_without_exiting_and_exposes_effects_status() {
    let td = tempdir().unwrap();
    let root = td.path().join("root");
    let cfg_path = td.path().join("config.json");
    let rt_dir = td.path().join("rt");
    let st_dir = td.path().join("st");
    fs::create_dir_all(root.join("sys/firmware/acpi")).unwrap();
    fs::write(
        root.join("sys/firmware/acpi/platform_profile"),
        "balanced\n",
    )
    .unwrap();
    fs::write(
        &cfg_path,
        r##"{"effects":{"active":"profile","params":{"profile":{"balanced":"#112233"}}}}"##,
    )
    .unwrap();

    let sysfs = SysfsBackend::with_root(&root);
    let (sd_tx, sd_rx) = tokio::sync::watch::channel(false);
    let rt_c = rt_dir.clone();
    let st_c = st_dir.clone();
    let cfg_c = cfg_path.clone();
    let handle = tokio::spawn(async move {
        run_daemon(sysfs, &cfg_c, &rt_c, &st_c, Some(sd_rx))
            .await
            .unwrap();
    });

    // Wait for initial status.json
    let st_file = rt_dir.join("status.json");
    let mut first = None;
    for _ in 0..40 {
        if let Ok(txt) = fs::read_to_string(&st_file) {
            if let Ok(st) = serde_json::from_str::<DaemonStatus>(&txt) {
                if st.effects.running {
                    first = Some(st);
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let st1 = first.expect("daemon wrote running effects status");
    assert_eq!(st1.effects.effect.as_deref(), Some("profile"));
    assert_eq!(st1.effects.rgb.as_deref(), Some("#112233"));

    // Modify config.json -> daemon hot-reloads without restarting
    fs::write(
        &cfg_path,
        r##"{"effects":{"active":"accent","params":{"accent":{"colour":"#abcdef"}}}}"##,
    )
    .unwrap();
    let mut reloaded = None;
    for _ in 0..40 {
        if let Ok(txt) = fs::read_to_string(&st_file) {
            if let Ok(st) = serde_json::from_str::<DaemonStatus>(&txt) {
                if st.effects.effect.as_deref() == Some("accent") {
                    reloaded = Some(st);
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let st2 = reloaded.expect("daemon hot-reloaded accent effect");
    assert_eq!(st2.pid, st1.pid);
    assert_eq!(st2.effects.rgb.as_deref(), Some("#abcdef"));

    let _ = sd_tx.send(true);
    handle.await.unwrap();
}

proptest! {
    #[test]
    fn prop_all_effects_evaluate_finite_rgb_over_arbitrary_time(
        t_s in -10000.0f64..100000.0,
        temp in -20.0f64..130.0,
        load in 0.0f64..120.0,
        mins in 0u32..1440,
        name in prop::sample::select(vec![
            "profile", "accent", "gradient", "rainbow", "temperature", "cpu", "night",
            "audio", "spectrum", "ambient", "static", "breathe", "candle"
        ]),
    ) {
        let mut cfg = EffectsConfig {
            active: Some(name.into()),
            fps: 30,
            ..Default::default()
        };
        cfg.params.insert("accent".into(), json!({"breathe": true, "colour": "#9e2a47"}));
        let inputs = RgbInputs {
            profile: Some(Profile::Performance),
            cpu_temp_c: Some(temp),
            gpu_temp_c: Some(temp * 0.9),
            cpu_load: Some(load),
            local_minutes_of_day: mins,
            audio: Some(AudioLevels { bass: 0.4, mid: 0.3, treble: 0.2, full: 0.5 }),
            ambient: Some([80, 140, 200]),
            ..Default::default()
        };
        let rgb = evaluate_effect_rgb_with_inputs(&cfg, &inputs, t_s);
        prop_assert!(rgb.len() == 3);
        prop_assert!(effect_max_fps(&cfg) >= 1.0);
    }
}

#[tokio::test]
async fn a8_journal_prereq_blocks_first_write_and_failed_restore_retains_journal() {
    use std::os::unix::fs::PermissionsExt;

    // 1) Read-only state parent must block creating/saving journal & writing the first effect frame.
    let td_ro = tempdir().unwrap();
    let ro_parent = td_ro.path().join("ro_parent");
    fs::create_dir_all(&ro_parent).unwrap();
    fs::set_permissions(&ro_parent, fs::Permissions::from_mode(0o555)).unwrap();
    let dbus_ro = MockDbusTransport::default();
    let mut cfg = EffectsConfig {
        active: Some("accent".into()),
        ..Default::default()
    };
    cfg.params
        .insert("accent".into(), json!({"colour": "#112233"}));
    let mut ro_runner = RgbRunner::new(&ro_parent.join("nested"));
    let wrote = ro_runner.step(&cfg, &dbus_ro, 10.0).await;
    // Restore directory permissions before asserts/tempdir drop cleanup.
    fs::set_permissions(&ro_parent, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(wrote.is_none());
    assert!(
        dbus_ro.kbd_effects.lock().unwrap().is_empty(),
        "must not write Aura frames when recovery journal cannot be saved"
    );
    assert!(ro_runner.status().error.is_some());

    // 2) Lost asusd during shutdown_and_restore keeps journal on disk; D-Bus read error on
    // startup is not mistaken for user takeover; reconnect recovers saved effect and clears journal.
    let td = tempdir().unwrap();
    let dbus = MockDbusTransport::default();
    let original = KbdEffect {
        mode: 0,
        zone: 0,
        colour1: [20, 40, 60],
        colour2: [0, 0, 0],
        speed: 1,
        direction: 0,
    };
    {
        let mut live = dbus.kbd_rgb.lock().unwrap();
        live.mode = 0;
        live.mode_data = original.clone();
        live.builtins.insert(0, original.clone());
    }
    let mut runner = RgbRunner::new(td.path());
    assert!(runner.step(&cfg, &dbus, 10.0).await.is_some());
    assert!(runner.journal_path().exists());

    // Simulate asusd failure during shutdown_and_restore -> journal MUST stay on disk!
    *dbus.fail_kbd_writes.lock().unwrap() = true;
    runner.shutdown_and_restore(&dbus).await;
    assert!(
        runner.journal_path().exists(),
        "journal must survive failed shutdown restore"
    );

    // Unavailable D-Bus read on recover_if_dirty must NOT treat read error as user takeover.
    let offline = asusius_sys::dbus::UnavailableDbusTransport::new("asusd offline");
    let runner_restart = RgbRunner::new(td.path());
    assert!(!runner_restart.recover_if_dirty(&offline).await);
    assert!(runner_restart.journal_path().exists());

    // Once asusd returns, recover_if_dirty restores original lighting and deletes journal.
    *dbus.fail_kbd_writes.lock().unwrap() = false;
    assert!(runner_restart.recover_if_dirty(&dbus).await);
    assert!(!runner_restart.journal_path().exists());
    assert_eq!(dbus.kbd_effects.lock().unwrap().last().unwrap(), &original);
}

#[tokio::test]
async fn rapid_consecutive_profile_switches_apply_immediately_without_throttle() {
    let td = tempdir().unwrap();
    let dbus = MockDbusTransport::default();
    let mut cfg = EffectsConfig {
        active: Some("profile".into()),
        fps: 30,
        max_write_hz: 1.0,
        smoothing_s: 0.25,
        params: Default::default(),
        notifications: EffectsNotificationsConfig::default(),
    };
    cfg.params.insert(
        "profile".into(),
        json!({"quiet": "#2f6fdf", "balanced": "#ffffff", "performance": "#ee0a0a"}),
    );

    let mut runner = RgbRunner::new(td.path());
    let mut inputs = RgbInputs {
        profile: Some(Profile::Balanced),
        ..Default::default()
    };
    assert_eq!(
        runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 10.00, false)
            .await,
        Some([255, 255, 255])
    );

    inputs.profile = Some(Profile::Performance);
    assert_eq!(
        runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 10.02, false)
            .await,
        Some([238, 10, 10])
    );

    inputs.profile = Some(Profile::Quiet);
    assert_eq!(
        runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 10.04, false)
            .await,
        Some([47, 111, 223])
    );
}

#[tokio::test]
async fn rgb_retries_after_backoff_and_invalidates_on_profile_switch() {
    let td = tempdir().unwrap();
    let dbus = MockDbusTransport::default();
    let mut cfg = EffectsConfig {
        active: Some("profile".into()),
        ..Default::default()
    };
    cfg.params.insert(
        "profile".into(),
        json!({"quiet": "#2f6fdf", "balanced": "#ffffff", "performance": "#ee0a0a"}),
    );

    let mut runner = RgbRunner::new(td.path());
    let mut inputs = RgbInputs {
        profile: Some(Profile::Quiet),
        ..Default::default()
    };

    // First write succeeds -> Quiet blue.
    assert_eq!(
        runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 10.0, false)
            .await,
        Some([47, 111, 223])
    );

    // Transient write failure on Performance enters backoff.
    *dbus.fail_kbd_writes.lock().unwrap() = true;
    inputs.profile = Some(Profile::Performance);
    assert_eq!(
        runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 11.0, false)
            .await,
        None
    );
    assert!(runner.status().error.is_some());
    assert!(!runner.needs_retry(11.5));
    assert!(runner.needs_retry(14.0));

    // After backoff expires and writes recover, retry succeeds automatically.
    *dbus.fail_kbd_writes.lock().unwrap() = false;
    assert_eq!(
        runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 14.0, false)
            .await,
        Some([238, 10, 10])
    );
    assert!(runner.status().error.is_none());

    // Failure again, then invalidate_cache (triggered on profile change) clears backoff immediately.
    *dbus.fail_kbd_writes.lock().unwrap() = true;
    inputs.profile = Some(Profile::Balanced);
    assert_eq!(
        runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 15.0, false)
            .await,
        None
    );
    *dbus.fail_kbd_writes.lock().unwrap() = false;
    runner.invalidate_cache();
    assert_eq!(
        runner
            .step_with_inputs(&cfg, &dbus, None, &inputs, 15.1, false)
            .await,
        Some([255, 255, 255])
    );
}

#[tokio::test]
async fn rgb_falls_back_to_writable_sysfs_when_asusd_unavailable() {
    let td = tempdir().unwrap();
    let root = td.path();
    let led_dir = root.join("sys/class/leds/asus::kbd_backlight");
    fs::create_dir_all(&led_dir).unwrap();
    fs::write(led_dir.join("brightness"), "3\n").unwrap();
    fs::write(led_dir.join("max_brightness"), "3\n").unwrap();
    fs::write(led_dir.join("kbd_rgb_mode"), "0\n").unwrap();

    let sysfs = SysfsBackend::with_root(root);
    let dbus = asusius_sys::dbus::UnavailableDbusTransport::new("asusd absent");
    let mut cfg = EffectsConfig {
        active: Some("profile".into()),
        ..Default::default()
    };
    cfg.params.insert(
        "profile".into(),
        json!({"quiet": "#2f6fdf", "balanced": "#ffffff", "performance": "#ee0a0a"}),
    );
    let mut runner = RgbRunner::new(root);
    let inputs = RgbInputs {
        profile: Some(Profile::Quiet),
        ..Default::default()
    };
    let wrote = runner
        .step_with_inputs(&cfg, &dbus, Some(&sysfs), &inputs, 10.0, false)
        .await;
    assert_eq!(wrote, Some([47, 111, 223]));
    assert!(runner.status().error.is_none());
    let raw = fs::read_to_string(led_dir.join("kbd_rgb_mode")).unwrap();
    assert!(raw.starts_with("0 0 47 111 223 "));
}

#[tokio::test]
async fn rgb_reports_explicit_error_when_asusd_unavailable_and_sysfs_readonly() {
    use std::os::unix::fs::PermissionsExt;

    let td = tempdir().unwrap();
    let root = td.path();
    let led_dir = root.join("sys/class/leds/asus::kbd_backlight");
    fs::create_dir_all(&led_dir).unwrap();
    fs::write(led_dir.join("brightness"), "3\n").unwrap();
    fs::write(led_dir.join("max_brightness"), "3\n").unwrap();
    let mode_path = led_dir.join("kbd_rgb_mode");
    fs::write(&mode_path, "0\n").unwrap();
    fs::set_permissions(&mode_path, fs::Permissions::from_mode(0o444)).unwrap();

    let sysfs = SysfsBackend::with_root(root);
    let dbus = asusius_sys::dbus::UnavailableDbusTransport::new("asusd absent");
    let cfg = EffectsConfig {
        active: Some("profile".into()),
        ..Default::default()
    };
    let mut runner = RgbRunner::new(root);
    let wrote = runner
        .step_with_inputs(
            &cfg,
            &dbus,
            Some(&sysfs),
            &RgbInputs::default(),
            10.0,
            false,
        )
        .await;
    // Restore write permission so tempdir cleans up reliably even under rootless containers.
    let _ = fs::set_permissions(&mode_path, fs::Permissions::from_mode(0o644));
    assert_eq!(wrote, None);
    let err = runner.status().error.as_deref().unwrap_or("");
    assert!(
        err.contains("kbd_rgb_mode") || err.contains("asusd"),
        "expected actionable error, got: {err}"
    );
}
