// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;

use asusius_helper::{run_cli, validate_at, write_batch_at, HelperError, MAX_BATCH};
use proptest::prelude::*;
use tempfile::tempdir;

fn mk(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, text).unwrap();
}

fn setup_fake_sysfs() -> tempfile::TempDir {
    let dir = tempdir().unwrap();
    let r = dir.path();

    mk(r, "sys/firmware/acpi/platform_profile", "balanced\n");
    mk(
        r,
        "sys/firmware/acpi/platform_profile_choices",
        "quiet balanced performance\n",
    );

    let a = "sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl";
    mk(r, &format!("{a}/type"), "integer\n");
    mk(r, &format!("{a}/min_value"), "5\n");
    mk(r, &format!("{a}/max_value"), "80\n");
    mk(r, &format!("{a}/scalar_increment"), "5\n");
    mk(r, &format!("{a}/current_value"), "40\n");

    let e = "sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target";
    mk(r, &format!("{e}/type"), "enumeration\n");
    mk(r, &format!("{e}/possible_values"), "75;80;87;\n");
    mk(r, &format!("{e}/current_value"), "87\n");

    mk(
        r,
        "sys/class/power_supply/BAT0/charge_control_end_threshold",
        "100\n",
    );

    mk(r, "sys/class/leds/asus::kbd_backlight/brightness", "1\n");
    mk(
        r,
        "sys/class/leds/asus::kbd_backlight/max_brightness",
        "3\n",
    );
    mk(r, "sys/class/leds/asus::kbd_backlight/kbd_rgb_mode", "0\n");
    mk(r, "sys/class/leds/asus::kbd_backlight/kbd_rgb_state", "0\n");

    mk(r, "sys/class/hwmon/hwmon3/name", "asus_custom_fan_curve\n");
    mk(r, "sys/class/hwmon/hwmon3/pwm1_enable", "2\n");
    mk(r, "sys/class/hwmon/hwmon3/pwm1_auto_point1_temp", "40\n");
    mk(r, "sys/class/hwmon/hwmon3/pwm1_auto_point1_pwm", "50\n");

    mk(r, "sys/class/hwmon/hwmon4/name", "coretemp\n");
    mk(r, "sys/class/hwmon/hwmon4/pwm1_auto_point1_pwm", "50\n");

    mk(r, "etc/passwd", "root:x:0:0:root:/root:/bin/bash\n");
    mk(r, "sys/power/state", "freeze mem\n");
    dir
}

#[test]
fn valid_writes_across_all_allowlisted_categories() {
    let dir = setup_fake_sysfs();
    let r = dir.path();

    write_batch_at(r, &[("/sys/firmware/acpi/platform_profile", "quiet")]).unwrap();
    // Sysfs opens omit O_TRUNC (kernel sysfs ignores truncation); on tmpfs regular files,
    // writing 5 bytes over "balanced\n" overwrites the leading bytes cleanly.
    assert!(
        fs::read_to_string(r.join("sys/firmware/acpi/platform_profile"))
            .unwrap()
            .starts_with("quiet")
    );

    write_batch_at(
        r,
        &[(
            "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value",
            "55",
        )],
    )
    .unwrap();
    assert!(fs::read_to_string(
        r.join("sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value")
    )
    .unwrap()
    .starts_with("55"));

    write_batch_at(
        r,
        &[(
            "/sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target/current_value",
            "80",
        )],
    )
    .unwrap();

    write_batch_at(
        r,
        &[(
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "80",
        )],
    )
    .unwrap();

    write_batch_at(
        r,
        &[("/sys/class/leds/asus::kbd_backlight/brightness", "3")],
    )
    .unwrap();

    write_batch_at(
        r,
        &[(
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
            "1 0 142 42 68 2",
        )],
    )
    .unwrap();

    write_batch_at(
        r,
        &[(
            "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
            "1 1 1 0 1",
        )],
    )
    .unwrap();

    write_batch_at(
        r,
        &[
            ("/sys/class/hwmon/hwmon3/pwm1_enable", "1"),
            ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_temp", "55"),
            ("/sys/class/hwmon/hwmon3/pwm1_auto_point1_pwm", "200"),
        ],
    )
    .unwrap();
}

#[test]
fn rejects_armoury_bounds_step_increment_and_bad_enum() {
    let dir = setup_fake_sysfs();
    let r = dir.path();
    let attr = "/sys/class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/current_value";
    for bad in [
        "0", "4", "81", "12", "-5", "abc", "5 ", "5;id", "", "1e2", "5²",
    ] {
        assert!(
            matches!(
                write_batch_at(r, &[(attr, bad)]),
                Err(HelperError::Rejected(_))
            ),
            "expected rejection for {bad:?}"
        );
    }

    let enum_attr =
        "/sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target/current_value";
    for bad in ["74", "85", "87;", ""] {
        assert!(matches!(
            write_batch_at(r, &[(enum_attr, bad)]),
            Err(HelperError::Rejected(_))
        ));
    }
}

#[test]
fn rejects_negative_or_inverted_firmware_bounds() {
    let dir = setup_fake_sysfs();
    let r = dir.path();
    let bad_dir = "sys/class/firmware-attributes/asus-armoury/attributes/bad_ppt";
    mk(r, &format!("{bad_dir}/type"), "integer\n");
    mk(r, &format!("{bad_dir}/min_value"), "-1\n");
    mk(r, &format!("{bad_dir}/max_value"), "80\n");
    mk(r, &format!("{bad_dir}/current_value"), "10\n");
    let p = "/sys/class/firmware-attributes/asus-armoury/attributes/bad_ppt/current_value";
    assert!(matches!(
        write_batch_at(r, &[(p, "10")]),
        Err(HelperError::Rejected(_))
    ));

    mk(r, &format!("{bad_dir}/min_value"), "90\n");
    mk(r, &format!("{bad_dir}/max_value"), "80\n");
    assert!(matches!(
        write_batch_at(r, &[(p, "85")]),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn rejects_disallowed_paths_traversal_and_nul_bytes() {
    let dir = setup_fake_sysfs();
    let r = dir.path();
    let bad_paths = [
        "/etc/passwd",
        "/sys/power/state",
        "relative/path",
        "/sys/class/power_supply/BAT0/status",
        "/sys/../etc/passwd",
        "/sys/class/firmware-attributes/asus-armoury/attributes/x/../../../../../../etc/passwd",
        "/sys/class/firmware-attributes/asus-armoury/attributes/BAD_UPPER/current_value",
        "/sys/class/leds/other_led/brightness",
        "/sys/class/hwmon/hwmon3/pwm9_auto_point1_pwm",
        "/sys/class/hwmon/hwmon3/pwm1_auto_point9_pwm",
        "/sys/class/power_supply/AC0/charge_control_end_threshold",
        "/sys/firmware/acpi/platform_profile\0extra",
    ];
    for p in bad_paths {
        assert!(
            matches!(
                write_batch_at(r, &[(p, "1")]),
                Err(HelperError::Rejected(_))
            ),
            "expected rejection for {p:?}"
        );
    }
    assert_eq!(
        fs::read_to_string(r.join("etc/passwd")).unwrap(),
        "root:x:0:0:root:/root:/bin/bash\n"
    );
}

#[test]
fn rejects_symlink_escape_and_leaf_filename_aliasing() {
    let dir = setup_fake_sysfs();
    let r = dir.path();

    // Direct symlink to /etc/passwd
    let evil = r.join("sys/class/firmware-attributes/asus-armoury/attributes/evil");
    fs::create_dir_all(&evil).unwrap();
    symlink(r.join("etc/passwd"), evil.join("current_value")).unwrap();
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/class/firmware-attributes/asus-armoury/attributes/evil/current_value",
                "1"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));

    // Leaf-name aliasing inside /sys (ppt_pl1_spl/current_value -> ../nv_temp_target/type)
    let alias = r.join("sys/class/firmware-attributes/asus-armoury/attributes/alias");
    fs::create_dir_all(&alias).unwrap();
    mk(
        r,
        "sys/class/firmware-attributes/asus-armoury/attributes/alias/type",
        "integer\n",
    );
    mk(
        r,
        "sys/class/firmware-attributes/asus-armoury/attributes/alias/min_value",
        "1\n",
    );
    mk(
        r,
        "sys/class/firmware-attributes/asus-armoury/attributes/alias/max_value",
        "10\n",
    );
    symlink(
        r.join("sys/class/firmware-attributes/asus-armoury/attributes/nv_temp_target/type"),
        alias.join("current_value"),
    )
    .unwrap();
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/class/firmware-attributes/asus-armoury/attributes/alias/current_value",
                "5"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn allows_valid_class_directory_symlink_to_sys_devices() {
    let dir = setup_fake_sysfs();
    let r = dir.path();

    let dev = r.join("sys/devices/virtual/power_supply/BAT0");
    fs::create_dir_all(&dev).unwrap();
    fs::write(dev.join("charge_control_end_threshold"), "90").unwrap();
    let class_bat = r.join("sys/class/power_supply/BAT0");
    fs::remove_dir_all(&class_bat).unwrap();
    symlink(&dev, &class_bat).unwrap();

    let path = "/sys/class/power_supply/BAT0/charge_control_end_threshold";
    let resolved = validate_at(r, path, "80").unwrap();
    assert_eq!(
        resolved,
        fs::canonicalize(dev.join("charge_control_end_threshold")).unwrap()
    );
    write_batch_at(r, &[(path, "80")]).unwrap();
    assert_eq!(
        fs::read_to_string(dev.join("charge_control_end_threshold")).unwrap(),
        "80"
    );
}

#[test]
fn rejects_wrong_hwmon_name_and_rgb_field_bounds() {
    let dir = setup_fake_sysfs();
    let r = dir.path();

    assert!(matches!(
        write_batch_at(r, &[("/sys/class/hwmon/hwmon4/pwm1_auto_point1_pwm", "50")]),
        Err(HelperError::Rejected(_))
    ));
    assert!(matches!(
        write_batch_at(r, &[("/sys/class/hwmon/hwmon3/pwm1_enable", "5")]),
        Err(HelperError::Rejected(_))
    ));
    assert!(matches!(
        write_batch_at(
            r,
            &[("/sys/class/hwmon/hwmon3/pwm1_auto_point1_temp", "126")]
        ),
        Err(HelperError::Rejected(_))
    ));
    assert!(matches!(
        write_batch_at(
            r,
            &[("/sys/class/hwmon/hwmon3/pwm1_auto_point1_pwm", "256")]
        ),
        Err(HelperError::Rejected(_))
    ));
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
                "1 2 3 4 5"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
                "1 0 2 0 1"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn batch_atomic_prevalidation_writes_nothing_when_second_entry_fails() {
    let dir = setup_fake_sysfs();
    let r = dir.path();

    let res = write_batch_at(
        r,
        &[
            (
                "/sys/class/power_supply/BAT0/charge_control_end_threshold",
                "80",
            ),
            ("/sys/class/leds/asus::kbd_backlight/brightness", "99"),
        ],
    );
    assert!(matches!(res, Err(HelperError::Rejected(_))));
    assert_eq!(
        fs::read_to_string(r.join("sys/class/power_supply/BAT0/charge_control_end_threshold"))
            .unwrap(),
        "100\n"
    );
}

#[test]
fn batch_rejects_empty_and_over_max_batch() {
    let dir = setup_fake_sysfs();
    let r = dir.path();
    assert!(matches!(
        write_batch_at(r, &[]),
        Err(HelperError::Rejected(_))
    ));
    let many = vec![
        (
            "/sys/class/power_supply/BAT0/charge_control_end_threshold",
            "80"
        );
        MAX_BATCH + 1
    ];
    assert!(matches!(
        write_batch_at(r, &many),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn rejects_non_regular_fifo_and_directory_targets() {
    let dir = setup_fake_sysfs();
    let r = dir.path();

    let fifo_path = r.join("sys/class/power_supply/BAT1/charge_control_end_threshold");
    fs::create_dir_all(fifo_path.parent().unwrap()).unwrap();
    let status = Command::new("mkfifo").arg(&fifo_path).status().unwrap();
    assert!(status.success());
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/class/power_supply/BAT1/charge_control_end_threshold",
                "80"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));

    let dir_target = r.join("sys/class/power_supply/BAT2/charge_control_end_threshold");
    fs::create_dir_all(&dir_target).unwrap();
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/class/power_supply/BAT2/charge_control_end_threshold",
                "80"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn cli_exit_codes_match_contract() {
    let dir = setup_fake_sysfs();
    let r = dir.path();

    assert_eq!(run_cli(&["read".into(), "/etc/passwd".into()], r), 2);
    assert_eq!(run_cli(&["write-batch".into(), "/a".into()], r), 2);
    assert_eq!(
        run_cli(&["write".into(), "/etc/passwd".into(), "1".into()], r),
        3
    );
    assert_eq!(
        run_cli(
            &[
                "write".into(),
                "/sys/class/power_supply/BAT0/charge_control_end_threshold".into(),
                "75".into()
            ],
            r
        ),
        0
    );

    // Read-only target returns exit code 4 (write failed)
    let p = r.join("sys/class/power_supply/BAT0/charge_control_end_threshold");
    fs::set_permissions(&p, Permissions::from_mode(0o444)).unwrap();
    assert_eq!(
        run_cli(
            &[
                "write".into(),
                "/sys/class/power_supply/BAT0/charge_control_end_threshold".into(),
                "70".into()
            ],
            r
        ),
        4
    );
    fs::set_permissions(&p, Permissions::from_mode(0o644)).unwrap();
}

proptest! {
    #[test]
    fn prop_hostile_paths_outside_allowlist_always_rejected(
        seg1 in "[a-zA-Z0-9_.-]{1,16}",
        seg2 in "[a-zA-Z0-9_.-]{1,16}",
        val in "[a-zA-Z0-9_ -]{1,16}",
    ) {
        let dir = setup_fake_sysfs();
        let path = format!("/{seg1}/{seg2}");
        prop_assert!(matches!(
            write_batch_at(dir.path(), &[(&path, &val)]),
            Err(HelperError::Rejected(_))
        ));
    }

    #[test]
    fn prop_battery_bounds_exact_20_to_100(pct in -500i64..500) {
        let dir = setup_fake_sysfs();
        let path = "/sys/class/power_supply/BAT0/charge_control_end_threshold";
        let s = pct.to_string();
        let res = write_batch_at(dir.path(), &[(path, &s)]);
        if (20..=100).contains(&pct) {
            prop_assert!(res.is_ok());
        } else {
            prop_assert!(matches!(res, Err(HelperError::Rejected(_))));
        }
    }

    #[test]
    fn prop_value_disallowed_punctuation_always_rejected(
        bad_ch in prop::sample::select(vec!['$', '`', '|', '&', '>', '<', '(', ')', '\n', '\r', '/', '\\', '\'', '"', '='])
    ) {
        let dir = setup_fake_sysfs();
        let val = format!("50{bad_ch}");
        let res = write_batch_at(
            dir.path(),
            &[("/sys/class/power_supply/BAT0/charge_control_end_threshold", &val)],
        );
        prop_assert!(matches!(res, Err(HelperError::Rejected(_))));
    }
}

#[test]
fn symlinked_class_leds_to_platform_driver_and_canonical_paths_both_work() {
    let dir = tempdir().unwrap();
    let r = dir.path();
    mk(
        r,
        "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/brightness",
        "1\n",
    );
    mk(
        r,
        "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/max_brightness",
        "3\n",
    );
    mk(
        r,
        "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_mode",
        "0\n",
    );
    mk(
        r,
        "sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_state",
        "0\n",
    );
    fs::create_dir_all(r.join("sys/class/leds")).unwrap();
    symlink(
        "../../devices/platform/asus-nb-wmi/leds/asus::kbd_backlight",
        r.join("sys/class/leds/asus::kbd_backlight"),
    )
    .unwrap();

    write_batch_at(
        r,
        &[
            ("/sys/class/leds/asus::kbd_backlight/brightness", "2"),
            (
                "/sys/class/leds/asus::kbd_backlight/kbd_rgb_mode",
                "1 0 158 42 71 0",
            ),
            (
                "/sys/class/leds/asus::kbd_backlight/kbd_rgb_state",
                "1 1 1 1 1",
            ),
            (
                "/sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/brightness",
                "3",
            ),
            (
                "/sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/kbd_rgb_mode",
                "0 0 255 255 255 1",
            ),
        ],
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(
            r.join("sys/devices/platform/asus-nb-wmi/leds/asus::kbd_backlight/brightness")
        )
        .unwrap(),
        "3\n"
    );

    // Traversal or evil driver name rejected even under platform leds.
    assert!(matches!(
        write_batch_at(
            r,
            &[(
                "/sys/devices/platform/asus-nb-wmi/leds/evil_dir/brightness",
                "1"
            )]
        ),
        Err(HelperError::Rejected(_))
    ));
}

#[test]
fn d4_partial_batch_write_reports_written_failed_and_skipped_targets() {
    use asusius_helper::{write_opened_targets, TargetWriteStatus};
    use std::io::{self, Write};

    enum MockTarget {
        OkBuf(Vec<u8>),
        FailEio,
    }

    impl Write for MockTarget {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self {
                Self::OkBuf(v) => v.write(buf),
                Self::FailEio => Err(io::Error::other("simulated EIO")),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let targets = vec![
        (
            MockTarget::OkBuf(Vec::new()),
            "80",
            "/sys/class/power_supply/BAT0/charge_control_end_threshold".to_string(),
        ),
        (
            MockTarget::FailEio,
            "1",
            "/sys/class/leds/asus::kbd_backlight/brightness".to_string(),
        ),
        (
            MockTarget::OkBuf(Vec::new()),
            "balanced",
            "/sys/firmware/acpi/platform_profile".to_string(),
        ),
    ];

    let report = write_opened_targets(targets);
    assert!(!report.all_ok());
    assert_eq!(report.results.len(), 3);
    assert_eq!(report.results[0].status, TargetWriteStatus::Written);
    assert_eq!(report.results[1].status, TargetWriteStatus::Failed);
    assert!(report.results[1]
        .error
        .as_deref()
        .unwrap()
        .contains("simulated EIO"));
    assert_eq!(report.results[2].status, TargetWriteStatus::Skipped);

    let summary = report.format_summary();
    assert!(
        summary.contains("written=[/sys/class/power_supply/BAT0/charge_control_end_threshold]"),
        "{summary}"
    );
    assert!(
        summary.contains("failed=[/sys/class/leds/asus::kbd_backlight/brightness=simulated EIO]"),
        "{summary}"
    );
    assert!(
        summary.contains("skipped=[/sys/firmware/acpi/platform_profile]"),
        "{summary}"
    );
    assert!(!summary.to_ascii_lowercase().contains("rolled back"));
}

#[test]
fn cli_supports_version_flag() {
    let dir = setup_fake_sysfs();
    let r = dir.path();
    assert_eq!(run_cli(&["--version".into()], r), 0);
    assert_eq!(run_cli(&["-V".into()], r), 0);
    assert_eq!(run_cli(&["--version".into(), "extra".into()], r), 2);
}

#[test]
fn armoury_without_type_falls_back_to_possible_values() {
    let dir = setup_fake_sysfs();
    let r = dir.path();
    let a = "sys/class/firmware-attributes/asus-armoury/attributes/minimal_enum";
    mk(r, &format!("{a}/possible_values"), "0;1;\n");
    mk(r, &format!("{a}/current_value"), "0\n");

    let path = "/sys/class/firmware-attributes/asus-armoury/attributes/minimal_enum/current_value";
    assert!(write_batch_at(r, &[(path, "1")]).is_ok());
    assert!(matches!(
        write_batch_at(r, &[(path, "2")]),
        Err(HelperError::Rejected(_))
    ));

    let no_meta = "sys/class/firmware-attributes/asus-armoury/attributes/no_meta";
    mk(r, &format!("{no_meta}/current_value"), "0\n");
    let no_meta_path =
        "/sys/class/firmware-attributes/asus-armoury/attributes/no_meta/current_value";
    assert!(matches!(
        write_batch_at(r, &[(no_meta_path, "0")]),
        Err(HelperError::Rejected(_))
    ));
}
