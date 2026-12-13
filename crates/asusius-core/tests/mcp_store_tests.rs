// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

use std::fs;

use asusius_core::mcp::{
    decide_approval, load_approvals_file, recent_audit, save_approvals_file, AccessLevel,
    AgentAccess, AgentStoreWatcher, ApprovalEntry, ApprovalQueueFile, ToolTier, PENDING_TTL_S,
};
use tempfile::tempdir;

fn mk_approval(id: &str, expires_at: f64) -> ApprovalEntry {
    ApprovalEntry {
        id: id.into(),
        tool: "set_power_limit".into(),
        tier: "high".into(),
        params: serde_json::json!({"name": "ppt_pl1_spl", "value": 45}),
        params_hash: "abc123".into(),
        summary: "set ppt_pl1_spl to 45".into(),
        reason: "benchmark".into(),
        client: "test-client".into(),
        session: "sess-1".into(),
        created_at: 100.0,
        expires_at,
        status: "pending".into(),
        decided_at: None,
        decided_by: None,
        use_by: None,
        used_at: None,
        execution_status: None,
        execution_detail: None,
    }
}

#[test]
fn agent_access_save_standing_grant_and_revoke_all() {
    let dir = tempdir().unwrap();
    let p = dir.path().join("agent.json");
    let mut acc = AgentAccess::default();
    assert!(acc
        .grant_standing(AccessLevel::Read, 600.0, 1000.0)
        .is_err());
    assert!(acc
        .grant_standing(AccessLevel::ControlBasic, 90000.0, 1000.0)
        .is_err());

    acc.grant_standing(AccessLevel::ControlBasic, 900.0, 1000.0)
        .unwrap();
    acc.save(&p).unwrap();

    let loaded = AgentAccess::load_or_default(&p);
    assert!(loaded.allows(ToolTier::Basic, 1200.0));
    assert!(loaded.pre_approved(ToolTier::Basic, 1200.0));

    let mut rev = loaded;
    rev.revoke_all(1300.0);
    rev.save(&p).unwrap();
    let after = AgentAccess::load_or_default(&p);
    assert!(!after.enabled);
    assert_eq!(after.level, AccessLevel::None);
    assert!(!after.allows(ToolTier::Read, 1301.0));
}

#[test]
fn decide_approval_lifecycle_and_watcher_polling() {
    let dir = tempdir().unwrap();
    let access_p = dir.path().join("agent.json");
    let approvals_p = dir.path().join("agent-approvals.json");
    let audit_p = dir.path().join("agent-audit.log");

    AgentAccess::default().save(&access_p).unwrap();
    save_approvals_file(
        &approvals_p,
        &ApprovalQueueFile {
            version: 1,
            requests: vec![
                mk_approval("0123456789abcdef", 100.0 + PENDING_TTL_S),
                mk_approval("fedcba9876543210", 100.0 + PENDING_TTL_S),
                mk_approval("1111111111111111", 150.0),
            ],
        },
    )
    .unwrap();

    let mut audit_lines = String::new();
    for i in 0..75 {
        audit_lines.push_str(&format!("{{\"seq\":{i}}}\n"));
    }
    audit_lines.push_str("{corrupt\n");
    fs::write(&audit_p, audit_lines).unwrap();

    let audit = recent_audit(&audit_p, 50);
    assert_eq!(audit.len(), 50);
    assert_eq!(audit[0]["seq"], 74);

    let mut watcher = AgentStoreWatcher::new(access_p.clone(), approvals_p.clone(), audit_p);
    let snap1 = watcher.poll_if_changed(false, 200.0).unwrap();
    assert_eq!(
        snap1.pending.len(),
        2,
        "expired 1111... must be filtered out"
    );
    assert!(
        watcher.poll_if_changed(false, 201.0).is_none(),
        "unchanged files skip reload"
    );
    assert!(
        watcher.poll_if_changed(true, 201.0).is_some(),
        "force reload returns snapshot"
    );

    let app = decide_approval(&approvals_p, "0123456789abcdef", true, 210.0).unwrap();
    assert_eq!(app.status, "approved");
    assert!(decide_approval(&approvals_p, "0123456789abcdef", false, 211.0).is_err());

    let denied = decide_approval(&approvals_p, "fedcba9876543210", false, 212.0).unwrap();
    assert_eq!(denied.status, "denied");
    assert_eq!(
        load_approvals_file(&approvals_p).requests[2].status,
        "expired"
    );
    assert!(watcher.poll_if_changed(false, 213.0).is_some());
}

macro_rules! access_matrix {
    ($($fn_name:ident => ($enabled:expr, $lvl:expr, $high:expr, $standing:expr, $tier:expr, $now:expr, $allow:expr, $pre:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let mut acc = AgentAccess {
                    enabled: $enabled,
                    level: $lvl,
                    high_risk_tools: $high,
                    ..AgentAccess::default()
                };
                if let Some((slvl, dur, start)) = $standing {
                    acc.standing_grant = Some(asusius_core::mcp::StandingGrant {
                        level: slvl,
                        granted_at: start,
                        expires_at: start + dur,
                    });
                }
                assert_eq!(acc.allows($tier, $now), $allow);
                assert_eq!(acc.pre_approved($tier, $now), $pre);
            }
        )+
    };
}

access_matrix! {
    am_disabled_read => (false, AccessLevel::Read, false, None::<(AccessLevel, f64, f64)>, ToolTier::Read, 100.0, false, false),
    am_disabled_basic => (false, AccessLevel::ControlBasic, false, None::<(AccessLevel, f64, f64)>, ToolTier::Basic, 100.0, false, false),
    am_disabled_all => (false, AccessLevel::ControlAll, true, None::<(AccessLevel, f64, f64)>, ToolTier::High, 100.0, false, false),
    am_none_read => (true, AccessLevel::None, false, None::<(AccessLevel, f64, f64)>, ToolTier::Read, 100.0, false, false),
    am_none_basic => (true, AccessLevel::None, false, None::<(AccessLevel, f64, f64)>, ToolTier::Basic, 100.0, false, false),
    am_none_high => (true, AccessLevel::None, true, None::<(AccessLevel, f64, f64)>, ToolTier::High, 100.0, false, false),
    am_read_read => (true, AccessLevel::Read, false, None::<(AccessLevel, f64, f64)>, ToolTier::Read, 100.0, true, false),
    am_read_basic => (true, AccessLevel::Read, false, None::<(AccessLevel, f64, f64)>, ToolTier::Basic, 100.0, false, false),
    am_read_high => (true, AccessLevel::Read, true, None::<(AccessLevel, f64, f64)>, ToolTier::High, 100.0, false, false),
    am_basic_read => (true, AccessLevel::ControlBasic, false, None::<(AccessLevel, f64, f64)>, ToolTier::Read, 100.0, true, false),
    am_basic_basic => (true, AccessLevel::ControlBasic, false, None::<(AccessLevel, f64, f64)>, ToolTier::Basic, 100.0, true, false),
    am_basic_high_off => (true, AccessLevel::ControlBasic, true, None::<(AccessLevel, f64, f64)>, ToolTier::High, 100.0, false, false),
    am_all_read => (true, AccessLevel::ControlAll, false, None::<(AccessLevel, f64, f64)>, ToolTier::Read, 100.0, true, false),
    am_all_basic => (true, AccessLevel::ControlAll, false, None::<(AccessLevel, f64, f64)>, ToolTier::Basic, 100.0, true, false),
    am_all_high_no_flag => (true, AccessLevel::ControlAll, false, None::<(AccessLevel, f64, f64)>, ToolTier::High, 100.0, false, false),
    am_all_high_flag => (true, AccessLevel::ControlAll, true, None::<(AccessLevel, f64, f64)>, ToolTier::High, 100.0, true, false),
    am_st_read_to_basic_active => (true, AccessLevel::Read, false, Some((AccessLevel::ControlBasic, 60.0, 90.0)), ToolTier::Basic, 100.0, true, true),
    am_st_read_to_basic_before => (true, AccessLevel::Read, false, Some((AccessLevel::ControlBasic, 60.0, 110.0)), ToolTier::Basic, 100.0, false, false),
    am_st_read_to_basic_expired => (true, AccessLevel::Read, false, Some((AccessLevel::ControlBasic, 60.0, 30.0)), ToolTier::Basic, 90.0, false, false),
    am_st_read_to_all_high_flag => (true, AccessLevel::Read, true, Some((AccessLevel::ControlAll, 60.0, 90.0)), ToolTier::High, 120.0, true, false),
    am_st_read_to_all_high_no_flag => (true, AccessLevel::Read, false, Some((AccessLevel::ControlAll, 60.0, 90.0)), ToolTier::High, 120.0, false, false),
    am_st_basic_does_not_preapprove_read => (true, AccessLevel::Read, false, Some((AccessLevel::ControlBasic, 60.0, 90.0)), ToolTier::Read, 120.0, true, false),
    am_st_basic_does_not_preapprove_high => (true, AccessLevel::Read, true, Some((AccessLevel::ControlBasic, 60.0, 90.0)), ToolTier::High, 120.0, false, false),
    am_st_none_to_basic => (true, AccessLevel::None, false, Some((AccessLevel::ControlBasic, 60.0, 90.0)), ToolTier::Basic, 120.0, true, true),
    am_st_disabled_blocks_standing => (false, AccessLevel::Read, false, Some((AccessLevel::ControlBasic, 60.0, 90.0)), ToolTier::Basic, 120.0, false, false),
    am_st_exact_start => (true, AccessLevel::Read, false, Some((AccessLevel::ControlBasic, 60.0, 100.0)), ToolTier::Basic, 100.0, true, true),
    am_st_1ms_before_end => (true, AccessLevel::Read, false, Some((AccessLevel::ControlBasic, 60.0, 100.0)), ToolTier::Basic, 159.999, true, true),
    am_st_at_end_exclusive => (true, AccessLevel::Read, false, Some((AccessLevel::ControlBasic, 60.0, 100.0)), ToolTier::Basic, 160.0, false, false),
}

macro_rules! fail_closed_json_cases {
    ($($fn_name:ident => $json_txt:expr),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let dir = tempdir().unwrap();
                let p = dir.path().join("agent.json");
                fs::write(&p, $json_txt).unwrap();
                let acc = AgentAccess::load_or_default(&p);
                assert!(!acc.enabled);
                assert_eq!(acc.level, AccessLevel::None);
                assert!(acc.error.is_some());
            }
        )+
    };
}

fail_closed_json_cases! {
    fc_bad_json => "{not valid",
    fc_array => "[]",
    fc_number => "42",
    fc_null => "null",
    fc_unknown_key => r#"{"version":1,"evil":true}"#,
    fc_bad_version => r#"{"version":2,"enabled":true,"level":"read"}"#,
    fc_bad_level => r#"{"version":1,"enabled":true,"level":"superuser"}"#,
    fc_st_read_level => r#"{"version":1,"enabled":true,"level":"read","standing_grant":{"level":"read","granted_at":10.0,"expires_at":20.0}}"#,
    fc_st_none_level => r#"{"version":1,"enabled":true,"level":"read","standing_grant":{"level":"none","granted_at":10.0,"expires_at":20.0}}"#,
    fc_st_inverted => r#"{"version":1,"enabled":true,"level":"read","standing_grant":{"level":"control-basic","granted_at":20.0,"expires_at":10.0}}"#,
    fc_st_over_24h => r#"{"version":1,"enabled":true,"level":"read","standing_grant":{"level":"control-basic","granted_at":10.0,"expires_at":90000.0}}"#,
    fc_type_mismatch_enabled => r#"{"version":1,"enabled":"yes","level":"read"}"#,
}

macro_rules! decide_error_cases {
    ($($fn_name:ident => ($id:expr, $now:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                let dir = tempdir().unwrap();
                let p = dir.path().join("agent-approvals.json");
                save_approvals_file(
                    &p,
                    &ApprovalQueueFile {
                        version: 1,
                        requests: vec![mk_approval("aaaaaaaaaaaaaaaa", 200.0)],
                    },
                )
                .unwrap();
                assert!(decide_approval(&p, $id, true, $now).is_err());
            }
        )+
    };
}

decide_error_cases! {
    de_missing_id => ("bbbbbbbbbbbbbbbb", 150.0),
    de_empty_id => ("", 150.0),
    de_expired_exact => ("aaaaaaaaaaaaaaaa", 200.0),
    de_expired_past => ("aaaaaaaaaaaaaaaa", 500.0),
}

macro_rules! parse_level_cases {
    ($($fn_name:ident => ($txt:expr, $expect:expr)),+ $(,)?) => {
        $(
            #[test]
            fn $fn_name() {
                assert_eq!(AccessLevel::parse($txt).ok(), $expect);
            }
        )+
    };
}

parse_level_cases! {
    pl_none => ("none", Some(AccessLevel::None)),
    pl_read => ("read", Some(AccessLevel::Read)),
    pl_basic => ("control-basic", Some(AccessLevel::ControlBasic)),
    pl_all => ("control-all", Some(AccessLevel::ControlAll)),
    pl_trim => ("  read  ", Some(AccessLevel::Read)),
    pl_bad_upper => ("READ", None),
    pl_bad_underscore => ("control_basic", None),
    pl_bad_empty => ("", None),
}

#[test]
fn revoke_all_and_cancel_writes_owner_audit_and_reads_legacy_jsonl() {
    use asusius_core::automation::{parse_rules_from_values, AutomationRule};
    use asusius_core::mcp::revoke_all_and_cancel;

    let dir = tempdir().unwrap();
    let access_p = dir.path().join("agent.json");
    let approvals_p = dir.path().join("agent-approvals.json");
    let audit_p = dir.path().join("agent-audit.log");
    let legacy_p = dir.path().join("agent-audit.jsonl");

    fs::write(
        &legacy_p,
        "{\"tool\":\"legacy\",\"decision\":\"executed\"}\n",
    )
    .unwrap();
    assert_eq!(recent_audit(&audit_p, 10).len(), 1);

    let mut acc = AgentAccess::default();
    acc.grant_standing(AccessLevel::ControlBasic, 600.0, 100.0)
        .unwrap();
    acc.save(&access_p).unwrap();
    save_approvals_file(
        &approvals_p,
        &ApprovalQueueFile {
            version: 1,
            requests: vec![mk_approval("0123456789abcdef", 700.0)],
        },
    )
    .unwrap();

    let cancelled = revoke_all_and_cancel(&access_p, &approvals_p, &audit_p, 200.0).unwrap();
    assert_eq!(cancelled, 1);
    let after = AgentAccess::load_or_default(&access_p);
    assert!(!after.enabled);
    assert_eq!(after.level, AccessLevel::None);
    assert!(after.standing_grant.is_none());
    assert_eq!(
        load_approvals_file(&approvals_p).requests[0].status,
        "cancelled"
    );
    let entries = recent_audit(&audit_p, 10);
    assert_eq!(entries[0]["tool"], "revoke_all");
    assert_eq!(entries[0]["decision"], "revoked");

    let rules = parse_rules_from_values(&[serde_json::json!({
        "id": "ac-perf",
        "name": "AC Performance",
        "enabled": true,
        "trigger": {"type": "power", "source": "ac"},
        "actions": [
            {"type": "profile", "value": "performance"},
            {"type": "charge_limit", "value": 80}
        ],
        "priority": 10,
        "debounce_s": 2,
        "restore": true
    })])
    .unwrap();
    assert_eq!(rules.len(), 1);
    let r: &AutomationRule = &rules[0];
    assert!(r.summary().contains("On AC power"));
}
