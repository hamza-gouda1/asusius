// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::time::Duration;

use asusius_core::models::{
    aura_direction_from_name, aura_speed_from_name, KbdEffect, TUF_DEVICE_TYPE,
};
use asusius_sys::dbus::{parse_introspect_nodes, DbusTransport, MockDbusTransport};
use asusius_sys::subproc::{
    analyze_pcm_s16le, average_frame_rgb, local_minutes_of_day, tzif_utc_offset_secs, AudioLevels,
    ManagedChild,
};

const FX608JHR_AURA_XML: &str = r#"
<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect">
      <arg type="s" direction="out"/>
    </method>
  </interface>
  <interface name="org.freedesktop.DBus.Peer">
    <method name="Ping"/>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="GetAll"/>
  </interface>
  <node name="tuf"/>
</node>
"#;

#[test]
fn parse_introspect_nodes_ignores_interfaces_and_extracts_tuf_on_real_asusd_xml() {
    let nodes = parse_introspect_nodes(FX608JHR_AURA_XML).unwrap();
    assert_eq!(nodes, vec!["tuf"]);
}

#[test]
fn parse_introspect_nodes_ignores_root_node_name_and_non_node_tags() {
    let xml = r#"
<node name="/xyz/ljones/aura">
  <interface name="org.freedesktop.DBus.Introspectable"/>
  <nodeinfo name="not_a_node"/>
  <node   name='rog_per_key' >
    <interface name="xyz.ljones.Aura"/>
  </node>
  <node name="aura-2"/>
  <node name="../escape"/>
  <node name="bad/slash"/>
</node>
"#;
    let nodes = parse_introspect_nodes(xml).unwrap();
    assert_eq!(nodes, vec!["aura-2", "rog_per_key"]);
}

#[test]
fn parse_introspect_nodes_rejects_entity_or_internal_dtd() {
    let evil = r#"<!DOCTYPE foo [ <!ENTITY xxe "boom"> ]><node><node name="tuf"/></node>"#;
    assert!(parse_introspect_nodes(evil).is_err());
    let oversize = format!("<node>{}</node>", " ".repeat((1 << 20) + 10));
    assert!(parse_introspect_nodes(&oversize).is_err());
}

#[test]
fn aura_speed_and_direction_name_roundtrips() {
    assert_eq!(aura_speed_from_name("Low"), 0);
    assert_eq!(aura_speed_from_name("Med"), 1);
    assert_eq!(aura_speed_from_name("High"), 2);
    assert_eq!(aura_speed_from_name("unknown"), 1);
    assert_eq!(aura_direction_from_name("Right"), 0);
    assert_eq!(aura_direction_from_name("Left"), 1);
    assert_eq!(aura_direction_from_name("Up"), 2);
    assert_eq!(aura_direction_from_name("Down"), 3);
}

#[tokio::test]
async fn mock_dbus_kbd_rgb_and_brightness_roundtrip() {
    let dbus = MockDbusTransport::default();
    let eff = KbdEffect {
        mode: 0,
        zone: 0,
        colour1: [0x9e, 0x2a, 0x47],
        colour2: [0, 0, 0],
        speed: 1,
        direction: 0,
    };
    dbus.set_kbd_effect(&eff).await.unwrap();
    let st = dbus.get_kbd_rgb().await.unwrap();
    assert_eq!(st.device_type, TUF_DEVICE_TYPE);
    assert_eq!(st.mode_data.colour1, [0x9e, 0x2a, 0x47]);
    assert_eq!(dbus.get_kbd_brightness().await.unwrap(), (3, 3));
    dbus.set_kbd_brightness(1).await.unwrap();
    assert_eq!(dbus.get_kbd_brightness().await.unwrap(), (1, 3));

    *dbus.fail_kbd_writes.lock().unwrap() = true;
    assert!(dbus.set_kbd_effect(&eff).await.is_err());
}

#[tokio::test]
async fn managed_child_kills_process_group_on_drop_zero_orphans() {
    let child = ManagedChild::spawn("sh", &["-c", "sleep 30 & wait"]).unwrap();
    let pid = child.id().expect("spawned pid");
    let proc_path = std::path::PathBuf::from(format!("/proc/{pid}"));
    assert!(proc_path.exists());
    drop(child);

    // Process group kill + reap wait
    let mut exited = false;
    for _ in 0..30 {
        if !proc_path.exists() {
            exited = true;
            break;
        }
        let stat_txt = std::fs::read_to_string(proc_path.join("stat")).unwrap_or_default();
        if stat_txt.contains(") Z ") {
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(exited, "ManagedChild pid {pid} remained alive after drop");
}

fn synth_sine_s16le(freq_hz: f64, sample_rate: f64, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len * 2);
    for i in 0..len {
        let s = (std::f64::consts::TAU * freq_hz * (i as f64) / sample_rate).sin();
        let q = (s * 24000.0).clamp(-32767.0, 32767.0) as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
    out
}

#[test]
fn goertzel_separates_bass_mid_and_treble_cleanly() {
    let bass = analyze_pcm_s16le(&synth_sine_s16le(110.0, 11025.0, 1024), 11025.0);
    assert!(bass.bass > bass.mid * 3.0 && bass.bass > bass.treble * 3.0);
    assert!(AudioLevels::default().by_band("bass") == 0.0);

    let mid = analyze_pcm_s16le(&synth_sine_s16le(1150.0, 11025.0, 1024), 11025.0);
    assert!(mid.mid > mid.bass * 3.0 && mid.mid > mid.treble * 3.0);

    let treble = analyze_pcm_s16le(&synth_sine_s16le(3300.0, 11025.0, 1024), 11025.0);
    assert!(treble.treble > treble.bass * 3.0 && treble.treble > treble.mid * 3.0);

    let silence = analyze_pcm_s16le(&vec![0u8; 512], 11025.0);
    assert_eq!(silence, AudioLevels::default());
}

#[test]
fn average_frame_rgb_ignores_dark_pixels_and_handles_black_frames() {
    let dark = vec![10u8; 16 * 9 * 3];
    assert_eq!(average_frame_rgb(&dark), [0, 0, 0]);

    let mut mixed = vec![5u8; 16 * 9 * 3];
    mixed[0] = 200;
    mixed[1] = 40;
    mixed[2] = 80;
    assert_eq!(average_frame_rgb(&mixed), [200, 40, 80]);
}

#[test]
fn tzif_parser_reads_synthetic_tzif_v1_offset_and_local_minutes_bounded() {
    // Minimal TZif v1 header: timecnt=0, typecnt=1, charcnt=4, utcoff=+7200 (UTC+2)
    let mut data = vec![0u8; 44 + 6 + 4];
    data[0..4].copy_from_slice(b"TZif");
    data[39] = 1; // typecnt = 1
    data[43] = 4; // charcnt = 4
    data[44..48].copy_from_slice(&(7200i32).to_be_bytes());
    assert_eq!(tzif_utc_offset_secs(&data, 1_700_000_000), Some(7200));
    assert!(local_minutes_of_day(1_700_000_000) < 1440);
}

#[test]
fn should_write_led_mode_respects_mismatch_ttl_and_invalidation() {
    use asusius_sys::dbus::should_write_led_mode;
    let t0 = std::time::Instant::now();
    let ttl = Duration::from_secs(2);

    // Empty cache (fresh or invalidated) always writes LedMode.
    assert!(should_write_led_mode(None, 0, t0, ttl));
    // Different mode always writes LedMode.
    assert!(should_write_led_mode(Some((1, t0)), 0, t0, ttl));
    // Same mode within TTL skips redundant bus traffic during high-FPS animations.
    assert!(!should_write_led_mode(
        Some((0, t0)),
        0,
        t0 + Duration::from_millis(500),
        ttl
    ));
    // Same mode after TTL expires self-heals external hardware/Fn-key drift.
    assert!(should_write_led_mode(
        Some((0, t0)),
        0,
        t0 + Duration::from_secs(2),
        ttl
    ));
}

#[test]
fn parse_asusd_ron_coexistence_detects_ac_battery_overrides() {
    use asusius_sys::sysfs::parse_asusd_ron_coexistence;

    let conflict_ron = r#"(
    change_platform_profile_on_battery: true,
    change_platform_profile_on_ac: true,
    platform_profile_on_battery: Quiet,
    platform_profile_on_ac: Performance,
    platform_profile_linked_epp: true,
)"#;
    let w = parse_asusd_ron_coexistence(conflict_ron);
    assert!(w.has_conflict());
    assert!(w.change_profile_on_ac);
    assert!(w.change_profile_on_battery);
    assert_eq!(w.ac_profile.as_deref(), Some("Performance"));
    assert_eq!(w.battery_profile.as_deref(), Some("Quiet"));
    assert!(w.linked_epp);
    assert!(w.summary().contains("Performance"));
    assert!(w.summary().contains("Quiet"));

    let clean_ron = r#"(
    change_platform_profile_on_battery: false,
    change_platform_profile_on_ac: false,
    platform_profile_linked_epp: false,
)"#;
    let clean = parse_asusd_ron_coexistence(clean_ron);
    assert!(!clean.has_conflict());
}

#[tokio::test]
#[ignore = "Requires live physical ASUS FX608JHR hardware with asusd running"]
async fn live_fx608jhr_aura_readback_check() {
    let dbus = asusius_sys::dbus::ZbusTransport::system()
        .await
        .expect("system D-Bus");
    let st = dbus
        .get_kbd_rgb()
        .await
        .expect("live Aura GetAll + AllModeData");
    assert_eq!(st.device_type, TUF_DEVICE_TYPE);
    assert!(st.supported_modes.contains(&0));
}
