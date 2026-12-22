use super::{CodexAdapter, CodexLaunch};
use crate::conversation::{
    Adapter, CheckedAction, CheckedOperation, ConversationEvent, EventMeta, ProviderId, StartSpec,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/codex/fixture.rs"
));

fn ready(f: &Fixture) -> (CodexAdapter, EventMeta) {
    let mut a = f.adapter();
    a.start(f.spec.clone()).unwrap();
    let meta = a.poll(Duration::ZERO).unwrap().remove(0).meta;
    (a, meta)
}

// The peer appends each frame before handling it. Its reply fences all earlier writes.
fn recorded(a: &mut CodexAdapter, f: &Fixture) -> Vec<Value> {
    let reply = a
        .rpc("model/list", json!({}), STARTUP, "barrier_timeout")
        .unwrap();
    assert!(reply["data"].is_array());
    let mut frames = f.log();
    assert_eq!(frames.pop().unwrap()["method"], "model/list");
    frames
}

fn compact(meta: &EventMeta) -> CheckedOperation {
    CheckedOperation::for_test(
        "op",
        meta.clone(),
        "thread/compact/start",
        CheckedAction::CodexCompact,
    )
}

fn ready_with_history(f: &Fixture) -> (CodexAdapter, EventMeta) {
    let (mut a, meta) = ready(f);
    a.stream.restore(&json!([{"id":"old","status":"completed","items":[{"type":"userMessage","id":"user-1"}]}]));
    (a, meta)
}

#[test]
fn compact_skips_empty_and_already_compacted_history_without_writing() {
    let f = Fixture::new("normal");
    let (mut a, meta) = ready(&f);
    assert_eq!(a.execute_checked(&compact(&meta)).unwrap_err().code, "no_history");
    a.stream.restore(&json!([
        {"id":"old","status":"completed","items":[{"type":"agentMessage","text":"answer"}]},
        {"id":"done","status":"completed","items":[{"type":"contextCompaction","id":"c"}]}
    ]));
    assert_eq!(a.execute_checked(&compact(&meta)).unwrap_err().code, "no_history");
    assert_eq!(recorded(&mut a, &f).len(), 3);
}

#[test]
fn image_catalog_asks_attached_service_for_the_verified_provider_only() {
    let f = Fixture::new("normal");
    let (mut adapter, _) = ready(&f);
    adapter.fetch_provider_models(Some("verified")).unwrap();
    let frames = recorded(&mut adapter, &f);
    let pages = &frames[3..];
    assert!(!pages.is_empty());
    for frame in pages {
        assert_eq!(frame["method"], "model/list");
        assert_eq!(frame["params"]["modelProvider"], "verified");
        assert_eq!(frame["params"]["includeHidden"], true);
    }
}

#[test]
fn compact_ack_is_only_rpc_acceptance_even_after_generic_turn_end() {
    let f = Fixture::new("normal");
    let (mut a, meta) = ready_with_history(&f);
    let ack = a.execute_checked(&compact(&meta)).unwrap();
    assert!(ack.accepted());
    assert_eq!(ack.op_id(), "op");
    assert_eq!(ack.native_id(), Some("3"));
    assert_eq!(a.model_result(&compact(&meta)), Some(crate::protocol::OperationOutcome::Accepted));
    let events = a.poll(Duration::ZERO).unwrap();
    assert!(
        matches!(events.as_slice(), [start, end] if matches!(start.event, ConversationEvent::TurnStarted{..}) && matches!(end.event, ConversationEvent::TurnEnded{..}))
    );
    assert_eq!(
        recorded(&mut a, &f)[3..],
        [json!({"id":3,"method":"thread/compact/start","params":{"threadId":"thread-1"}})]
    );
}

#[test]
fn compact_requires_the_new_dedicated_turn_and_its_matching_completed_item() {
    use crate::protocol::OperationOutcome::{Accepted, Applied, CompactionInterrupted};
    for (scenario, outcome, boundaries) in [
        ("compact-receipt", Applied, 1),
        ("compact-receipt-legacy", Applied, 1),
        ("compact-receipt-auto", Accepted, 1),
        ("compact-receipt-stopped", CompactionInterrupted, 0),
        ("compact-receipt-wrong", Accepted, 0),
    ] {
        let f = Fixture::new(scenario);
        let (mut adapter, meta) = ready_with_history(&f);
        let op = compact(&meta);
        assert!(adapter.execute_checked(&op).unwrap().accepted());
        assert_eq!(adapter.model_result(&op), None, "{scenario}");
        recorded(&mut adapter, &f);
        let events = adapter.poll(Duration::ZERO).unwrap();
        assert_eq!(adapter.model_result(&op), Some(outcome), "{scenario}");
        let seen = events.iter().filter(|e| matches!(e.event, ConversationEvent::CompactionBoundary)).count();
        assert_eq!(seen, boundaries, "{scenario}");
        if outcome == Applied {
            assert_eq!(adapter.execute_checked(&op).unwrap_err().code, "no_history");
        }
    }
}

#[test]
fn skills_only_show_current_enabled_entries_and_revoke_on_change() {
    let f = Fixture::new("skills-revoke");
    let (mut a, _) = ready(&f);
    a.refresh_catalogs().unwrap();
    assert_eq!(a.list_commands().len(), 2);
    a.poll(Duration::from_millis(100)).unwrap();
    assert!(a.list_commands().is_empty());
}

#[test]
fn change_during_refresh_discards_the_reply() {
    let f = Fixture::new("skills-race");
    let (mut a, _) = ready(&f);
    assert!(a.refresh_catalogs().is_err());
    assert!(a.skills_need_refresh());
    assert!(a.list_commands().is_empty());
}

#[test]
fn compact_rejects_wrong_source_old_connection_and_pending_approval_without_writing() {
    let f = Fixture::new("normal");
    let (mut a, meta) = ready(&f);
    let wrong = CheckedOperation::for_test(
        "op",
        meta.clone(),
        "thread/compact/start extra",
        CheckedAction::CodexCompact,
    );
    assert_eq!(a.execute_checked(&wrong).unwrap_err().code, "unsupported");
    assert_eq!(recorded(&mut a, &f).len(), 3);
    a.shutdown().unwrap();
    a.resume(meta.session_id.clone()).unwrap();
    assert_eq!(
        a.execute_checked(&compact(&meta)).unwrap_err().code,
        "unsupported"
    );
    assert_eq!(recorded(&mut a, &f).len(), 7);

    let f = Fixture::new("worker-approval");
    let (mut a, meta) = ready(&f);
    assert!(
        a.poll(Duration::from_millis(100))
            .unwrap()
            .iter()
            .any(|e| matches!(e.event, ConversationEvent::ApprovalRequested { .. }))
    );
    assert_eq!(
        a.execute_checked(&compact(&meta)).unwrap_err().code,
        "unsupported"
    );
    assert_eq!(recorded(&mut a, &f).len(), 3);
}

#[test]
fn compact_rpc_error_or_unmatched_ack_never_falls_back() {
    for (scenario, code) in [
        ("compact-error", "rpc_rejected"),
        ("compact-unmatched", "delivery_unknown"),
    ] {
        let f = Fixture::new(scenario);
        let (mut a, meta) = ready_with_history(&f);
        let err = a.execute_checked(&compact(&meta)).unwrap_err();
        assert_eq!(err.code, code);
        assert!(!err.retryable);
        let frames = recorded(&mut a, &f);
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[3]["method"], "thread/compact/start");
        assert_eq!(frames[3]["params"], json!({"threadId":"thread-1"}));
    }
}

fn skill(meta: &EventMeta, scope: &str, text: &str, version: &str) -> CheckedOperation {
    CheckedOperation::skill(
        meta.clone(),
        "skill".into(),
        scope.into(),
        "fixture-skill".into(),
        version.into(),
        text.into(),
    )
}

fn verified_project(a: &mut CodexAdapter, f: &Fixture) -> (String, String) {
    let path = f.dir.join(".agents").join("skills").join("fixture-skill").join("SKILL.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "---\nname: fixture-skill\ndescription: sample\n---\nproject",
    )
    .unwrap();
    a.verifier.account = Some(a.settings.account_revision);
    a.skills = a.parse_skills(&json!({"data":[{"cwd":f.dir,"errors":[],"skills":[{
        "name":"fixture-skill","description":"sample","enabled":true,"pluginId":null,"path":path,"scope":"repo"
    }]}]})).unwrap().verify(&Default::default());
    (
        a.skills[0].path.clone(),
        a.skills[0].locked_version.clone().unwrap(),
    )
}

#[test]
fn same_name_requires_a_unique_locked_copy_and_matching_text() {
    let f = Fixture::new("skills-pair");
    let (mut a, meta) = ready(&f);
    a.refresh_catalogs().unwrap();
    let b = format!("{}/B/SKILL.md", f.dir.display());
    let selected = skill(&meta, "repo", "$fixture-skill", &b);
    assert_eq!(
        a.execute_checked(&selected).unwrap_err().code,
        "unsupported"
    );
    let (b, ticket) = verified_project(&mut a, &f);
    let selected = skill(&meta, "repo", "$fixture-skill", &ticket);
    for bad in [
        skill(&meta, "user", "$fixture-skill", &ticket),
        skill(&meta, "repo", "$fixture-skill", "v1"),
        skill(&meta, "repo", "", &ticket),
        skill(&meta, "repo", "$other", &ticket),
        skill(&meta, "repo", "$fixture-skill $fixture-skill", &ticket),
    ] {
        assert_eq!(a.execute_checked(&bad).unwrap_err().code, "unsupported");
    }
    let ack = a.execute_checked(&selected).unwrap();
    assert_eq!(ack.native_id(), Some("turn-1"));
    assert!(a.execute_checked(&compact(&meta)).is_err());
    let frames = recorded(&mut a, &f);
    assert_eq!(frames.len(), 6);
    assert_eq!(frames[5]["method"], "turn/start");
    assert_eq!(frames[5]["params"]["threadId"], "thread-1");
    assert_eq!(
        frames[5]["params"]["input"],
        json!([
            {"type":"text","text":"$fixture-skill","text_elements":[]},
            {"type":"skill","name":"fixture-skill","path":b}
        ])
    );
}

#[test]
fn duplicate_or_revoked_target_does_not_write() {
    for scenario in ["skills-duplicate", "skills-revoke"] {
        let f = Fixture::new(scenario);
        let (mut a, meta) = ready(&f);
        a.refresh_catalogs().unwrap();
        let (_, ticket) = verified_project(&mut a, &f);
        if scenario == "skills-duplicate" {
            let duplicate = a.skills[0].command.clone();
            a.skills.push(super::Skill {
                command: duplicate,
                scope: "repo".into(),
                path: a.skills[0].path.clone(),
                locked_version: Some(ticket.clone()),
                fingerprint: None,
            });
        }
        if scenario == "skills-revoke" {
            // Hold the actual notification for execute_checked to drain, without polling.
            let change = a.read(STARTUP).unwrap().unwrap();
            a.buffered.push_back(change);
        }
        assert_eq!(
            a.execute_checked(&skill(&meta, "repo", "$fixture-skill", &ticket))
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert_eq!(recorded(&mut a, &f).len(), 5);
    }
}

#[test]
fn failed_refresh_drops_previous_choices() {
    let f = Fixture::new("skills-failure");
    let (mut a, meta) = ready(&f);
    a.refresh_catalogs().unwrap();
    assert_eq!(a.list_commands().len(), 2);
    let (_, ticket) = verified_project(&mut a, &f);
    assert!(a.refresh_catalogs().is_err());
    assert!(a.skills_need_refresh());
    assert!(a.list_commands().is_empty());
    assert_eq!(
        a.execute_checked(&skill(&meta, "repo", "$fixture-skill", &ticket))
            .unwrap_err()
            .code,
        "unsupported"
    );
    assert_eq!(recorded(&mut a, &f).len(), 7);
}

#[test]
fn invalidation_survives_diagnostic_eviction_and_failed_refresh() {
    let f = Fixture::new("skills-overflow");
    let (mut a, meta) = ready_with_history(&f);
    a.refresh_catalogs().unwrap();
    assert!(!a.skills_need_refresh());
    assert!(a.execute_checked(&compact(&meta)).unwrap().accepted());
    let diagnostics = a.take_unmapped_frames();
    assert_eq!(diagnostics.len(), 64);
    assert!(diagnostics.iter().all(|frame| matches!(frame, super::CodexInbound::Notification{method,..} if method=="fixture/noise")));
    assert!(a.list_commands().is_empty());
    assert!(a.skills_need_refresh());
    assert!(a.refresh_catalogs().is_err());
    assert!(a.skills_need_refresh());
    a.refresh_catalogs().unwrap();
    assert!(!a.skills_need_refresh());
    assert_eq!(a.list_commands().len(), 2);
}

#[test]
fn checked_skill_distinguishes_rejection_from_missing_ack_after_completion() {
    for (scenario, expected) in [
        ("skills-rejected", "rpc_rejected"),
        ("skills-missing-reply", "delivery_unknown"),
    ] {
        let f = Fixture::new(scenario);
        let (mut a, meta) = ready(&f);
        a.refresh_catalogs().unwrap();
        let (b, ticket) = verified_project(&mut a, &f);
        let err = a.execute_checked(&skill(&meta, "repo", "$fixture-skill", &ticket)).unwrap_err();
        let frames = recorded(&mut a, &f);
        assert_eq!(frames.len(), 6);
        assert_eq!(frames[5]["method"], "turn/start");
        assert_eq!(frames[5]["params"]["input"][1]["path"], b);
        if scenario == "skills-missing-reply" {
            assert!(
                a.poll(Duration::ZERO)
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e.event, ConversationEvent::TurnEnded { .. }))
            );
        }
        assert_eq!(err.code, expected);
        assert!(!err.retryable);
    }
}

#[test]
fn missing_enabled_invalidates_catalog() {
    invalid_enabled("skills-missing-enabled");
}

#[test]
fn string_enabled_invalidates_catalog() {
    invalid_enabled("skills-string-enabled");
}

fn invalid_enabled(scenario: &str) {
    let f = Fixture::new(scenario);
    let (mut a, _) = ready(&f);
    assert_eq!(a.refresh_catalogs().unwrap_err().code, "invalid_catalog");
    assert!(a.list_commands().is_empty());
    assert!(a.skills_need_refresh());
}

#[test]
fn stale_turn_or_approval_cannot_steer_or_interrupt() {
    use crate::conversation::{SendInput, SendIntent};
    for scenario in ["normal", "turns"] {
        let f = Fixture::new(scenario);
        let (mut adapter, meta) = ready(&f);
        adapter
            .send(SendInput {
                text: "begin".into(),
                attachments: vec![],
                intent: SendIntent::NewTurn,
            })
            .unwrap();
        let target = if scenario == "normal" {
            "old-turn"
        } else {
            "turn-1"
        };
        for guidance in [Some("guide".into()), None] {
            let op = CheckedOperation::turn(meta.clone(), "test".into(), target.into(), guidance);
            assert!(adapter.execute_checked(&op).is_err());
        }
        let frames = recorded(&mut adapter, &f);
        assert!(frames.iter().all(|frame| !matches!(
            frame["method"].as_str(),
            Some("turn/steer" | "turn/interrupt")
        )));
    }
}

#[test]
fn live_model_choices_are_exposed_to_worker() {
    let f = Fixture::new("settings");
    let (mut a, _) = ready(&f);
    a.refresh_model_options().unwrap();
    let worker: &dyn Adapter = &a;
    assert_eq!(worker.model_options().unwrap().current, "fake-model");
}

#[test]
fn worker_model_read_finishes_on_poll_and_drops_a_changed_account() {
    let f = Fixture::new("settings");
    let (mut a, _) = ready(&f);
    a.request_model_options().unwrap();
    a.request_model_options().unwrap();
    assert!(a.model_options().is_none());
    let deadline = std::time::Instant::now() + STARTUP;
    while a.model_options().is_none() && std::time::Instant::now() < deadline {
        a.poll(Duration::from_millis(25)).unwrap();
    }
    assert_eq!(a.model_options().unwrap().current, "fake-model");
    assert_eq!(
        f.log()
            .iter()
            .filter(|v| v["method"] == "model/list")
            .count(),
        1
    );
    a.request_model_options().unwrap();
    a.settings.account_changed();
    recorded(&mut a, &f);
    assert!(a.model_options().is_none());
}

#[test]
fn settings_are_scoped_correlated_and_do_not_send_the_draft() {
    use crate::protocol::OperationOutcome::*;
    let f = Fixture::new("settings");
    let (mut a, meta) = ready(&f);
    let w: &mut dyn Adapter = &mut a;
    w.refresh_model_options().unwrap();
    let old = w.model_options().unwrap();
    let old_effort = w.reasoning_options().unwrap();
    assert_eq!(old.values, ["fake-model", "other"]);
    assert_eq!(old_effort.values, ["low"]);
    let select = |options: &crate::protocol::ModelOptions, value: &str| {
        CheckedOperation::model(meta.clone(), value.into(), options, value.into())
    };
    let before = f.log().len();
    for op in [
        select(&old, "hidden"),
        select(&old_effort, "high"),
        select(&old, ""),
        select(&old, "fake-model"),
    ] {
        assert!(w.execute_checked(&op).is_err());
    }
    assert_eq!(before, f.log().len());
    let op = select(&old, "other");
    assert!(w.execute_checked(&op).unwrap().accepted());
    assert_eq!(w.model_result(&op), Some(Applied));
    let next = w.reasoning_options().unwrap();
    assert_eq!(next.current, "medium");
    assert_eq!(next.values, ["medium", "high"]);
    let n = f.log().len();
    assert!(w.execute_checked(&op).is_err());
    assert!(w.execute_checked(&select(&old_effort, "high")).is_err());
    assert_eq!(n, f.log().len());
    let high = select(&next, "high");
    assert!(w.execute_checked(&high).unwrap().accepted());
    assert_eq!(w.model_result(&high), Some(Applied));
    assert_eq!(w.model_result(&op), Some(Unknown));
    assert_eq!(w.reasoning_options().unwrap().current, "high");
    assert!(!f.log().iter().any(|v| v["method"] == "turn/start"));
    w.send(crate::conversation::SendInput {
        text: "hello".into(),
        attachments: vec![],
        intent: crate::conversation::SendIntent::NewTurn,
    })
    .unwrap();
}

#[test]
fn running_codex_keeps_verified_choices_but_only_writes_after_turn_end() {
    use crate::conversation::{SendInput, SendIntent};
    use crate::protocol::OperationOutcome::Applied;

    let f = Fixture::new("settings");
    let (mut a, meta) = ready(&f);
    a.refresh_model_options().unwrap();
    let model = a.model_options().unwrap();
    let effort = a.reasoning_options().unwrap();
    a.send(SendInput {
        text: "hello".into(),
        attachments: vec![],
        intent: SendIntent::NewTurn,
    }).unwrap();
    assert_eq!(a.model_options().as_ref(), Some(&model));
    assert_eq!(a.reasoning_options().as_ref(), Some(&effort));
    let op = CheckedOperation::model(meta, "next".into(), &model, "other".into());
    assert!(a.execute_checked(&op).is_err());
    assert!(!recorded(&mut a, &f).iter().any(|v| v["method"] == "thread/settings/update"));

    a.interrupt().unwrap();
    assert!(a.poll(Duration::ZERO).unwrap().iter().any(|e| {
        matches!(&e.event, ConversationEvent::TurnEnded { turn_id, .. } if turn_id == "turn-1")
    }));
    assert!(a.execute_checked(&op).unwrap().accepted());
    assert_eq!(a.model_result(&op), Some(Applied));
    assert_eq!(a.model_options().unwrap().current, "other");
    assert_eq!(a.reasoning_options().unwrap().current, "medium");
    let wire = recorded(&mut a, &f);
    assert_eq!(wire.iter().filter(|v| v["method"] == "thread/settings/update").count(), 1);
    assert_eq!(wire.last().unwrap()["method"], "thread/read");
    assert_eq!(wire.last().unwrap()["params"]["includeTurns"], false);
}

#[test]
fn empty_settings_reply_is_not_a_result() {
    use crate::protocol::OperationOutcome::*;
    for (scenario, expected) in [
        ("settings-reject", Rejected),
        ("settings-mismatch", Mismatch),
        ("settings-foreign", Unknown),
        ("settings-revoke", Unknown),
    ] {
        let f = Fixture::new(scenario);
        let (mut a, meta) = ready(&f);
        a.refresh_model_options().unwrap();
        let op = CheckedOperation::model(
            meta,
            "switch".into(),
            &a.model_options().unwrap(),
            "other".into(),
        );
        assert_eq!(
            a.execute_checked(&op).unwrap().accepted(),
            expected != Rejected
        );
        assert_eq!(a.model_result(&op), Some(expected), "{scenario}");
        if expected == Rejected {
            assert_eq!(a.model_options().unwrap().current, "fake-model");
            assert_eq!(a.reasoning_options().unwrap().current, "low");
        }
        assert!(a.execute_checked(&op).is_err());
    }
}

#[test]
fn account_metadata_ignores_display_names_and_expires_on_change() {
    for scenario in [
        "account-missing",
        "account-race",
        "account-change",
        "normal",
    ] {
        let f = Fixture::new(scenario);
        let (mut a, _) = ready(&f);
        let c = a.read_account_identity().unwrap();
        a.poll(Duration::from_millis(60)).unwrap();
        assert_eq!(
            c.as_ref().is_some_and(|c| a.account_candidate_current(c)),
            scenario == "normal"
        );
        if let Some(c) = c {
            assert_eq!(c.workspace_id, "opaque-workspace");
            a.shutdown().unwrap();
            assert!(!a.account_candidate_current(&c));
        }
    }
}

#[test]
fn only_explicit_null_is_an_unset_effort() {
    use crate::protocol::OperationOutcome::Applied;
    for scenario in [
        "settings-null",
        "settings-missing",
        "settings-blank",
        "settings-bad",
        "settings-unknown",
        "settings-late",
    ] {
        let f = Fixture::new(scenario);
        let (mut a, meta) = ready(&f);
        let refreshed = a.refresh_model_options();
        if scenario == "settings-late" {
            let op = CheckedOperation::model(
                meta,
                "late".into(),
                &a.model_options().unwrap(),
                "other".into(),
            );
            a.execute_checked(&op).unwrap();
            assert_eq!(a.model_result(&op), Some(Applied));
            assert_eq!(
                f.log()
                    .iter()
                    .filter(|r| r["method"] == "thread/settings/update")
                    .count(),
                1
            );
        } else if scenario == "settings-null" {
            refreshed.unwrap();
            let menu = a.reasoning_options().unwrap();
            assert!(menu.current.is_empty());
            assert_eq!(menu.values, ["low"]);
            let n = f.log().len();
            let blank = CheckedOperation::model(meta.clone(), "blank".into(), &menu, String::new());
            assert!(a.execute_checked(&blank).is_err());
            assert_eq!(n, f.log().len());
            let op = CheckedOperation::model(meta, "valid".into(), &menu, "low".into());
            a.execute_checked(&op).unwrap();
            assert_eq!(a.model_result(&op), Some(Applied));
            assert_eq!(a.reasoning_options().unwrap().current, "low");
        } else {
            assert!(a.reasoning_options().is_none());
        }
    }
}

/// No user turn, no account request. Only a new isolated thread and settings.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires the local app-server executable and macOS sandbox"]
fn offline_installed_codex_settings() {
    use crate::protocol::OperationOutcome::Applied;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().canonicalize().unwrap();
    let binary = std::env::var_os("MATOU_TEST_CODEX_BIN").unwrap();
    let profile = r#"(version 1)(allow default)(deny network*)(deny mach-lookup (global-name "com.apple.securityd"))(deny file-read* (regex #"^/Users/[^/]+/(Library/Keychains|\.codex|\.claude)"))"#;
    let launch = CodexLaunch {
        executable: "/usr/bin/sandbox-exec".into(),
        args: vec!["-p".into(), profile.into(), binary],
        env: [
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), dir.clone().into_os_string()),
            ("TMPDIR".into(), dir.clone().into_os_string()),
            ("CODEX_HOME".into(), dir.clone().into_os_string()),
        ]
        .into(),
        inherit_env: false,
        ..Default::default()
    };
    let spec = StartSpec {
        card_id: "isolated".into(),
        generation: 1,
        provider: ProviderId::Codex,
        cwd: dir,
    };
    let mut a = CodexAdapter::new(launch, spec.clone());
    a.start(spec).unwrap();
    let live = a.poll(Duration::ZERO).unwrap().remove(0).meta;
    a.refresh_model_options().unwrap();
    // An isolated, network-denied thread exercises the real settings
    // protocol. No request ever starts a turn in a different service tier.
    if a.speed_options().is_some() {
        let model = a.model_options().unwrap().current;
        let before = a.permission_fact();
        for tier in ["priority", "default"] {
            let options = a.speed_options().unwrap();
            let op = CheckedOperation::model(live.clone(), tier.into(), &options, tier.into());
            assert!(a.execute_checked(&op).unwrap().accepted());
            assert_eq!(a.model_result(&op), Some(Applied));
            assert_eq!(a.speed_options().unwrap().current, tier);
            assert_eq!(a.model_options().unwrap().current, model);
            assert_eq!(a.permission_fact(), before);
        }
        println!("service tier round trip confirmed");
    }
    for menu in [false, true] {
        let options = if menu {
            a.reasoning_options()
        } else {
            a.model_options()
        }
        .unwrap();
        let value = options
            .values
            .iter()
            .find(|v| **v != options.current)
            .unwrap()
            .clone();
        let op = CheckedOperation::model(
            live.clone(),
            options.option.clone(),
            &options,
            value.clone(),
        );
        assert!(a.execute_checked(&op).unwrap().accepted());
        assert_eq!(a.model_result(&op), Some(Applied));
        assert_eq!(
            if menu {
                a.reasoning_options()
            } else {
                a.model_options()
            }
            .unwrap()
            .current,
            value
        );
    }
    a.shutdown().unwrap();
}

#[test]
fn live_catalog_change_retry_and_settings_are_independent() {
    use crate::protocol::Discovery;
    let f = Fixture::new("settings-catalog");
    let (mut a, _) = ready(&f);
    a.refresh_model_options().unwrap();
    let original = (a.model_options().unwrap(), a.reasoning_options().unwrap());
    let get = |a: &mut CodexAdapter, retry| {
        let mut s = a.discovery(retry).unwrap();
        for _ in 0..30 {
            if !matches!(*s, Discovery::Loading) {
                break;
            }
            a.poll(Duration::from_millis(25)).unwrap();
            s = a.discovery(false).unwrap();
        }
        s
    };
    assert_eq!(*get(&mut a, false), Discovery::Failed);
    assert!(a.list_commands().is_empty());
    for _ in 0..100 {
        assert_eq!(*a.discovery(false).unwrap(), Discovery::Failed);
    }
    let result = get(&mut a, true);
    let Discovery::Ready(names) = &*result else {
        panic!("{result:?}")
    };
    assert_eq!(
        names.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(),
        ["review", "review", "审查", "model"]
    );
    assert_ne!(names[0].source, names[1].source);
    assert_eq!(
        (a.model_options().unwrap(), a.reasoning_options().unwrap()),
        original
    );
    assert_eq!(
        f.log()
            .iter()
            .filter(|v| v["method"] == "skills/list")
            .count(),
        3
    );
    a.shutdown().unwrap();
    assert!(a.discovery(false).is_none());
}

#[test]
fn live_catalog_slow_reply_does_not_block_approval_or_accept_late_results() {
    use crate::protocol::Discovery;
    let f = Fixture::new("worker-approval");
    let (mut a, _) = ready(&f);
    let start = std::time::Instant::now();
    assert_eq!(*a.discovery(false).unwrap(), Discovery::Loading);
    let mut approval = false;
    while start.elapsed() < Duration::from_millis(500) {
        approval |= a
            .poll(Duration::from_millis(20))
            .unwrap()
            .iter()
            .any(|e| matches!(e.event, ConversationEvent::ApprovalRequested { .. }));
        if approval {
            break;
        }
    }
    assert!(approval);
    let (id, deadline) = a.skill_request.as_mut().unwrap();
    let old = id.clone();
    *deadline = std::time::Instant::now();
    assert_eq!(*a.discovery(false).unwrap(), Discovery::Failed);
    assert_eq!(*a.discovery(true).unwrap(), Discovery::Loading);
    a.route(super::CodexInbound::Response {
        id: old,
        result: Some(json!({"data":[]})),
        error: None,
    })
    .unwrap();
    assert_eq!(*a.discovery(false).unwrap(), Discovery::Loading);
}

#[test]
fn live_catalog_invalidation_loop_stops_and_new_project_reuses_rpc_number_safely() {
    use crate::protocol::Discovery;
    let first = Fixture::new("skills-race");
    let second = Fixture::new("normal");
    let (mut a, _) = ready(&first);
    let _ = a.discovery(false);
    for _ in 0..20 {
        a.poll(Duration::from_millis(25)).unwrap();
        if *a.discovery(false).unwrap() == Discovery::Failed {
            break;
        }
    }
    assert_eq!(*a.discovery(false).unwrap(), Discovery::Failed);
    assert_eq!(
        first
            .log()
            .iter()
            .filter(|v| v["method"] == "skills/list")
            .count(),
        2
    );
    a.shutdown().unwrap();
    a.launch = second.launch.clone();
    a.start(second.spec.clone()).unwrap();
    assert_eq!(*a.discovery(false).unwrap(), Discovery::Loading);
    for _ in 0..20 {
        a.poll(Duration::from_millis(25)).unwrap();
        if !a.list_commands().is_empty() {
            break;
        }
    }
    assert_eq!(first.log()[3]["id"], second.log()[3]["id"]);
    assert_eq!(a.skills.len(), 1);
    assert!(std::path::Path::new(&a.skills[0].path).starts_with(&second.dir));
}

#[test]
fn unlisted_provider_model_is_the_only_worker_choice_and_turn_uses_it() {
    use crate::conversation::{
        ConversationWorker, EngineState, SendInput, SendIntent, TurnEndReason, WorkerCommand, WorkerEvent,
    };
    let timeout = Duration::from_secs(4);
    let f = Fixture::new("settings-unlisted");
    let (worker, events) = ConversationWorker::spawn(
        f.spec.card_id.clone(), ProviderId::Codex, Box::new(f.adapter()),
    );
    worker.send_command(WorkerCommand::Start(f.spec.clone())).unwrap();
    let generation = loop {
        if let WorkerEvent::Envelope(e) = events.recv_timeout(timeout).unwrap()
            && matches!(e.event, ConversationEvent::Ready)
        {
            break e.meta.generation;
        }
    };
    while !matches!(events.recv_timeout(timeout).unwrap(), WorkerEvent::State(EngineState::Ready { idle: true, .. })) {}
    worker.refresh_models(generation).recv_timeout(timeout).unwrap();
    let menu = worker.models.lock().unwrap().clone();
    worker.send_command(WorkerCommand::Send(SendInput {
        text: "hello".into(),
        attachments: Vec::new(),
        intent: SendIntent::NewTurn,
    })).unwrap();
    loop {
        if let WorkerEvent::Envelope(e) = events.recv_timeout(timeout).unwrap()
            && let ConversationEvent::TurnEnded { reason, .. } = e.event
        {
            assert_eq!(reason, TurnEndReason::Completed);
            break;
        }
    }
    worker.shutdown().unwrap();
    let wire = f.log();
    let turns: Vec<_> = wire.iter().filter(|v| v["method"] == "turn/start").collect();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["params"]["threadId"], "thread-1");
    assert!(turns[0]["params"].get("model").is_none());
    assert!(!wire.iter().any(|v| v["method"] == "thread/settings/update"));
    println!("ready, one turn/start using thread model, completed; menu={:?}", menu.model);
    let model = menu.model.unwrap();
    assert_eq!(model.current, "deepseek-chat");
    assert_eq!(model.values, ["deepseek-chat"]);
    assert!(menu.reasoning.is_none());
}

#[test]
fn unlisted_model_requires_a_matching_provider_choice_and_no_hidden_entry() {
    for scenario in ["settings-unlisted-official", "settings-unlisted-mismatch",
        "settings-unlisted-hidden", "settings-unlisted-config"] {
        let f = Fixture::new(scenario);
        let (mut a, _) = ready(&f);
        assert!(a.refresh_model_options().is_err(), "{scenario}");
        assert!(a.model_options().is_none());
    }
    let f = Fixture::new("settings-unlisted-config");
    let mut a = f.adapter();
    a.set_model("deepseek-chat").unwrap();
    a.start(f.spec.clone()).unwrap();
    a.refresh_model_options().unwrap();
    assert_eq!(a.model_ids(), ["deepseek-chat"]);
    assert_eq!(a.model_options().unwrap().values, ["deepseek-chat"]);
    assert!(a.reasoning_options().is_none());
}

#[test]
fn permission_fact_tracks_only_complete_same_thread_updates_and_revokes_old_grants() {
    use crate::protocol::{ApprovalPolicy, PermissionFact, Reviewer, SandboxScope};
    let f = Fixture::new("settings");
    let (mut a, meta) = ready(&f);
    a.refresh_model_options().unwrap();
    let old = CheckedOperation::model(meta, "old".into(), &a.model_options().unwrap(), "other".into());
    let initial = a.permission_fact().unwrap();
    let before = f.log();
    let update = |a: &mut CodexAdapter, thread: &str, settings: Value| {
        a.route(super::CodexInbound::Notification {
            method: "thread/settings/updated".into(),
            params: json!({"threadId":thread,"threadSettings":settings}),
        }).unwrap();
    };
    let full = json!({
        "sandboxPolicy":{"type":"readOnly","networkAccess":false},
        "approvalPolicy":"never","approvalsReviewer":"user"
    });
    update(&mut a, "another", full.clone());
    assert_eq!(a.permission_fact(), Some(initial));
    update(&mut a, "thread-1", full.clone());
    assert_eq!(a.permission_fact(), Some(PermissionFact::Codex { plan: false,
        sandbox: SandboxScope::ReadOnly, approval: ApprovalPolicy::Never, reviewer: Reviewer::User,
    }));
    assert!(a.execute_checked(&old).is_err());
    for field in ["approvalPolicy", "approvalsReviewer", "sandboxPolicy"] {
        for value in [Value::Null, json!("unknown")] {
            update(&mut a, "thread-1", full.clone());
            let mut invalid = full.clone();
            invalid[field] = value;
            update(&mut a, "thread-1", invalid);
            assert_eq!(a.permission_fact(), None);
        }
    }
    let sample: Value = serde_json::from_str(include_str!("../../../tests/fixtures/codex/handshake.json")).unwrap();
    let mut workspace = sample["threadReply"].clone();
    workspace["sandboxPolicy"] = workspace["sandbox"].take();
    workspace["sandboxPolicy"]["writableRoots"] = json!(["/private/fixture"]);
    update(&mut a, "thread-1", workspace.clone());
    let fact = a.permission_fact().unwrap();
    assert!(matches!(fact, PermissionFact::Codex {
        sandbox: SandboxScope::Workspace { extra_roots: true, temp: true }, ..
    }));
    assert!(!serde_json::to_string(&fact).unwrap().contains("private"));
    for key in ["writableRoots", "excludeTmpdirEnvVar", "excludeSlashTmp"] {
        let mut partial = workspace.clone();
        partial["sandboxPolicy"].as_object_mut().unwrap().remove(key);
        update(&mut a, "thread-1", partial);
        assert_eq!(a.permission_fact(), None);
    }
    assert_eq!(before, f.log());
}

#[test]
fn local_skill_copies_recheck_identity_and_content_before_turn() {
    let mut f = Fixture::new("normal");
    let home = f.dir.join("personal");
    f.launch
        .env
        .insert(if cfg!(windows) {"USERPROFILE"} else {"HOME"}.into(), home.clone().into_os_string());
    let (mut a, meta) = ready(&f);
    let mut rows = Vec::new();
    for (scope, root) in [
        ("repo", f.dir.join(".agents")),
        ("user", home.join(".codex")),
    ] {
        let path = root.join("skills").join("fixture-skill").join("SKILL.md");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            format!("---\nname: fixture-skill\ndescription: sample\n---\n{scope}"),
        )
        .unwrap();
        rows.push(
            json!({"name":"fixture-skill","description":"sample","enabled":true,
            "pluginId":null,"path":path,"scope":scope}),
        );
    }
    let reply = json!({"data":[{"cwd":f.dir,"errors":[],"skills":rows}]});
    a.verifier.account = Some(a.settings.account_revision);
    a.skills = a.parse_skills(&reply).unwrap().verify(&Default::default());
    let versions: Vec<_> = a
        .skills
        .iter()
        .map(|s| s.locked_version.clone().expect("verified local copy"))
        .collect();
    assert_ne!(versions[0], versions[1]);
    let path = PathBuf::from(&a.skills[0].path);
    let original = fs::read(&path).unwrap();
    let project = skill(&meta, "repo", "$fixture-skill", &versions[0]);
    fs::write(
        &path,
        String::from_utf8(original.clone())
            .unwrap()
            .replace("repo", "edit"),
    )
    .unwrap();
    assert!(a.execute_checked(&project).is_err());
    fs::rename(&path, path.with_extension("old")).unwrap();
    fs::write(&path, original).unwrap();
    assert!(a.execute_checked(&project).is_err());
    assert_eq!(recorded(&mut a, &f).len(), 3);
    let personal = skill(&meta, "user", "before $fixture-skill after", &versions[1]);
    a.execute_checked(&personal).unwrap();
    let frames = recorded(&mut a, &f);
    let turns: Vec<_> = frames
        .iter()
        .filter(|frame| frame["method"] == "turn/start")
        .collect();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["params"]["input"][1]["path"], rows[1]["path"]);
    assert_eq!(
        turns[0]["params"]["input"][0]["text"],
        "before $fixture-skill after"
    );
}

#[test]
fn local_skill_rejects_outside_plugin_duplicate_size_and_links() {
    let f = Fixture::new("normal");
    let (mut a, _) = ready(&f);
    let (path, _) = verified_project(&mut a, &f);
    let item = json!({"name":"fixture-skill","scope":"repo","path":path,"enabled":true,"description":"sample","pluginId":null});
    let disabled = |items: Value| {
        let rows = a
            .parse_skills(&json!({"data":[{"cwd":f.dir,"skills":items,"errors":[]}]}))
            .unwrap().verify(&Default::default());
        assert!(rows.iter().all(|s| s.locked_version.is_none()));
    };
    disabled(json!([item, item]));
    for (field, value) in [
        ("pluginId", json!("plugin")),
        ("scope", json!("user")),
        ("scope", json!("system")),
        ("hidden", json!(true)),
        ("userInvocable", json!(false)),
        ("enabled", json!(false)),
    ] {
        let mut row = item.clone();
        row[field] = value;
        disabled(json!([row]));
    }
    let other = f.dir.join("elsewhere");
    fs::rename(&path, &other).unwrap();
    fs::hard_link(&other, &path).unwrap();
    disabled(json!([item]));
    fs::remove_file(&path).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&other, &path).unwrap();
        disabled(json!([item]));
        fs::remove_file(&path).unwrap();
    }
    fs::write(
        &path,
        format!(
            "---\nname: fixture-skill\ndescription: sample\n---\n{}",
            "a".repeat(128 * 1024)
        ),
    )
    .unwrap();
    disabled(json!([item]));
}

#[cfg(windows)]
#[test]
fn local_skill_windows_lease_denies_write_delete_and_parent_rename() {
    let f = Fixture::new("normal");
    let (mut a, _) = ready(&f);
    let (path, _) = verified_project(&mut a, &f);
    let lease =
        super::local_skill::verify(None, &f.dir, "repo", "fixture-skill", &path).unwrap();
    let parent = std::path::Path::new(&path).parent().unwrap();
    assert!(fs::write(&path, "changed").is_err());
    assert!(fs::remove_file(&path).is_err());
    assert!(fs::rename(parent, f.dir.join("moved")).is_err());
    assert!(fs::read(&path).is_ok());
    drop(lease);
    fs::write(&path, "changed").unwrap();
}

#[cfg(windows)]
#[test]
fn local_skill_catalog_only_accepts_the_same_windows_directory() {
    let f = Fixture::new("normal");
    let (a, _) = ready(&f);
    let cwd = f.dir.to_str().unwrap();
    let extended = format!(r"\\?\{cwd}");
    let row = |cwd: &str| json!({"cwd":cwd,"errors":[],"skills":[]});
    assert!(a.parse_skills(&json!({"data":[row(&extended)]})).is_ok());
    assert!(a.parse_skills(&json!({"data":[row(&extended),row(cwd)]})).is_err());
    for other in [format!(r"{extended}\other"), format!(r"{extended}\.."), format!(r"{cwd}-other")] {
        assert!(a.parse_skills(&json!({"data":[row(&other)]})).is_err());
    }
}

fn skill_batch(f: &Fixture) -> Value {
    let mut rows = Vec::new();
    for n in 1..=121 {
        let name = format!("example-{n}");
        let path = f.dir.join(".agents").join("skills").join(&name).join("SKILL.md");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("---\nname: {name}\ndescription: sample\n---\n{n}")).unwrap();
        rows.push(json!({"name":name,"description":"sample","enabled":true,"path":path,"scope":"repo"}));
    }
    json!({"data":[{"cwd":f.dir,"errors":[],"skills":rows}]})
}

fn announce_batch(a: &mut CodexAdapter, rows: Value) {
    let id = super::RequestId::Text("batch".into());
    a.verifier.account = Some(a.settings.account_revision);
    a.skill_request = Some((id.clone(), std::time::Instant::now() + STARTUP));
    a.discovery = Some(std::sync::Arc::new(crate::protocol::Discovery::Loading));
    a.route(super::CodexInbound::Response { id, result: Some(rows), error: None }).unwrap();
}

#[test]
fn local_skill_large_catalog_verifies_last_entry() {
    use crate::protocol::Discovery;
    let f = Fixture::new("normal");
    let (mut a, meta) = ready(&f);
    announce_batch(&mut a, skill_batch(&f));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = a.discovery(false).unwrap();
        if let Discovery::Ready(items) = snapshot.as_ref() {
            assert_eq!(items.len(), 121);
            assert_eq!(items.iter().filter(|item| item.skill_ticket.is_some()).count(), 121);
            assert_eq!(items[119].name, "example-120");
            assert!(std::sync::Arc::ptr_eq(&snapshot, &a.discovery(false).unwrap()));
            let selected = CheckedOperation::skill(
                meta.clone(), "skill".into(), "repo".into(), items[119].name.clone(),
                items[119].skill_ticket.clone().unwrap(), "$example-120".into(),
            );
            assert!(a.execute_checked(&selected).unwrap().accepted());
            let path = f.dir.join(".agents").join("skills").join("example-120").join("SKILL.md");
            assert_eq!(recorded(&mut a, &f).last().unwrap()["params"]["input"][1]["path"], json!(path));
            break;
        }
        assert!(matches!(*snapshot, Discovery::Loading) && std::time::Instant::now() < deadline);
        a.poll(Duration::from_millis(5)).unwrap();
    }
}

#[test]
fn local_skill_late_batch_cannot_restore_revoked_tickets() {
    use crate::conversation::{SendInput, SendIntent};
    use crate::protocol::Discovery;
    for cause in ["account/updated", "skills/changed", "revision", "reconnect"] {
        let f = Fixture::new("turns");
        let (mut a, _) = ready(&f);
        let mut batch = a.parse_skills(&skill_batch(&f)).unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        batch.before_return = Some(wait);
        a.queue_skills(batch);
        assert!(a.send(SendInput {
            text: "hello".into(), attachments: vec![], intent: SendIntent::NewTurn,
        }).unwrap().accepted);
        assert!(a.poll(Duration::ZERO).unwrap().iter().any(|event| {
            matches!(event.event, ConversationEvent::ApprovalRequested { .. })
        }));
        assert!(matches!(*a.discovery(false).unwrap(), Discovery::Loading));
        let next = Fixture::new("normal");
        match cause {
            "reconnect" => {
                a.shutdown().unwrap();
                a.launch = next.launch.clone();
                a.start(next.spec.clone()).unwrap();
            }
            "revision" => a.settings.account_changed(),
            method => a.route(super::CodexInbound::Notification {
                method: method.into(), params: json!({}),
            }).unwrap(),
        }
        assert!(matches!(*a.discovery(false).unwrap(), Discovery::Loading));
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            a.poll(Duration::from_millis(10)).unwrap();
            if let Discovery::Ready(items) = &*a.discovery(false).unwrap() {
                assert_eq!(items.len(), 1);
                assert!(items[0].skill_ticket.is_none());
                assert_eq!(a.skills.len(), 1);
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{cause}");
        }
    }
}

#[test]
fn skill_list_retains_valid_rows_when_a_plugin_reports_a_broken_file() {
    let f = Fixture::new("normal");
    let (a, _) = ready(&f);
    let mut reply = skill_batch(&f);
    let batch = reply["data"][0]["skills"].as_array().unwrap();
    let failed = batch[0]["path"].clone();
    let all = batch.len();
    reply["data"][0]["errors"] = json!([{"path":failed,"message":"Invalid file"}]);
    let parsed = a.parse_skills(&reply).unwrap();
    assert_eq!(parsed.skills.len(), all - 1);
    reply["data"][0]["errors"] = json!([{"message":"Whole project unavailable"}]);
    assert!(a.parse_skills(&reply).is_err());
}

#[test]
fn local_skill_live_server_not_just_thread_version() {
    for (agent, expected) in [
        ("matou/0.169.1 (Windows 10; x86_64)", true),
        ("matou/0.169.10 (Windows 10; x86_64)", false),
        ("matou/0.170.0 other/0.169.1", false),
        ("missing", false),
    ] {
        let f = Fixture::new("normal");
        let path = PathBuf::from(&f.launch.args[0]).with_file_name("handshake.json");
        let mut fixture: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        fixture["initialize"]["userAgent"] = json!(agent);
        fs::write(path, fixture.to_string()).unwrap();
        let (a, _) = ready(&f);
        assert_eq!(a.skill_session, expected, "{agent}");
    }
}

#[test]
fn local_skill_silent_start_stops_peer_before_releasing_lease() {
    let f = Fixture::new("start-unconfirmed");
    let (mut a, meta) = ready(&f);
    let (_, ticket) = verified_project(&mut a, &f);
    let selected = skill(&meta, "repo", "$fixture-skill", &ticket);
    assert_eq!(a.execute_checked(&selected).unwrap_err().code, "delivery_unknown");
    assert!(a.skill_lease.is_some());
    *a.unknown_skill_deadline.as_mut().unwrap() = std::time::Instant::now();
    assert_eq!(a.poll(Duration::ZERO).unwrap_err().code, "delivery_unknown");
    assert!(a.process.is_none() && a.skill_lease.is_none());
}

#[test]
fn local_skill_lease_outlives_ack_and_unrelated_completion() {
    let f = Fixture::new("normal");
    let (mut a, meta) = ready(&f);
    let (_, ticket) = verified_project(&mut a, &f);
    let selected = skill(&meta, "repo", "$fixture-skill", &ticket);
    a.execute_checked(&selected).unwrap();
    assert!(a.skill_lease.is_some());
    a.route(super::CodexInbound::Notification {
        method: "item/completed".into(),
        params: json!({"threadId":"thread-1","turnId":"turn-1","item":{
            "type":"agentMessage","id":"comment","text":"working","phase":"commentary"
        }}),
    }).unwrap();
    assert!(a.skill_lease.is_some());
    for id in ["unrelated", "turn-1"] {
        a.route(super::CodexInbound::Notification {
            method: "turn/completed".into(),
            params: json!({"threadId":"thread-1","turn":{"id":id,"status":"completed"}}),
        })
        .unwrap();
        assert_eq!(a.skill_lease.is_some(), id != "turn-1");
    }
}

#[test]
fn goal_uses_the_actual_thread_budget_and_rejects_an_intervening_change() {
    use crate::protocol::{GoalChoice::*, GoalPhase, GoalUsage, OperationOutcome};
    let f = Fixture::new("goal");
    fs::write(&f.launch.args[0], r#"
const fs = require('fs'), cwd = process.cwd(), send = x => console.log(JSON.stringify(x));
const sandbox = {type:'readOnly',networkAccess:false,readOnlyAccess:{type:'fullAccess'}};
let goal = null;
require('readline').createInterface({input:process.stdin}).on('line', line => {
 const {method,id,params:p} = JSON.parse(line);
 fs.appendFileSync(process.env.MATOU_CODEX_LOG, line+'\n');
 const ok = result => send({id,result});
 if(method==='initialize') return ok({codexHome:cwd,platformFamily:'windows',platformOs:'windows',userAgent:'test/0.169.1'});
 if(method==='thread/start') return ok({thread:{id:'t',cwd,cliVersion:'0.169.1',modelProvider:'sample',turns:[]},
   cwd,model:'test',modelProvider:'sample',sandbox,approvalPolicy:'on-request',approvalsReviewer:'user',reasoningEffort:null});
 if(method==='windowsSandbox/readiness') return ok({status:'ready'});
 if(method==='thread/goal/get') {
   if(fs.existsSync(process.env.MATOU_CODEX_LOG+'.changed')) goal = {...goal,objective:'another goal',updatedAt:120};
   return ok({goal});
 }
 if(method==='thread/goal/set' && p.origin==='user' && p.threadId==='t') {
   goal = {createdAt:100,updatedAt:101,tokensUsed:0,...goal,...p};
   send({method:'thread/goal/updated',params:{threadId:'t',turnId:null,goal}});
   return ok({goal});
 }
});"#).unwrap();
    let (mut a, meta) = ready(&f);
    a.managed = CodexAdapter::managed(f.launch.clone(), f.spec.clone(), f.dir.clone()).0.managed;
    a.sandbox_ready = true;
    a.goals.observe("t", Some(&Value::Null));
    let first = CheckedOperation::session_goal(meta.clone(), "start".into(),
        a.codex_goal().unwrap().ticket.clone(), StartTokens(2_000), "only say ok".into());
    assert!(a.execute_checked(&first).unwrap().accepted());
    assert_eq!(a.model_result(&first), Some(OperationOutcome::Applied));
    let active = a.codex_goal().unwrap();
    assert_eq!(active.phase, GoalPhase::Active);
    assert_eq!(active.usage, GoalUsage::Tokens { used: 0, budget: Some(2_000) });
    let pause = CheckedOperation::session_goal(meta, "pause".into(), active.ticket.clone(), Pause, String::new());
    fs::write(f.dir.join("wire.jsonl.changed"), "").unwrap();
    assert!(a.execute_checked(&pause).is_err());
    let writes: Vec<_> = f.log().into_iter().filter(|f| f["method"] == "thread/goal/set").collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0]["params"], json!({"threadId":"t","origin":"user","status":"active",
        "objective":"only say ok","tokenBudget":2_000}));
    assert_eq!(a.codex_goal().unwrap().objective, "another goal");
}

#[test]
fn codex_permission_only_switches_user_reviewed_read_only_policy() {
    use crate::protocol::{ApprovalPolicy::*, PermissionFact, Reviewer::*, SandboxScope::*};
    let change = |sandbox, approval, reviewer| PermissionFact::Codex { plan: false, sandbox, approval, reviewer }
        .plan_change(ProviderId::Codex);
    assert_eq!(change(ReadOnly, OnRequest, User), Some(("on-request", "untrusted")));
    assert_eq!(change(ReadOnly, Untrusted, User), Some(("untrusted", "on-request")));
    assert_eq!(change(ReadOnly, Never, User), None);
    assert_eq!(change(ReadOnly, OnRequest, Guardian), None);
    assert_eq!(change(Unrestricted, OnRequest, User), None);
}

#[test]
fn codex_permission_requires_both_frames_and_the_unchanged_sandbox() {
    use crate::protocol::OperationOutcome;
    for scenario in ["before", "after", "reverse", "wrong-thread", "wrong-id", "missing", "roots", "network", "reviewer", "revoked", "unchanged", "unmanaged", "older", "online", "reject",
        "plan", "plan-missing-exit", "plan-wrong-mode", "plan-effort", "plan-approval"] {
        let f = Fixture::new(scenario);
        fs::write(&f.launch.args[0], r#"
const fs=require('fs'), mode=process.env.MATOU_CODEX_SCENARIO, cwd=process.cwd();
const send=x=>console.log(JSON.stringify(x));
const sandbox={type:'readOnly',networkAccess:false,readOnlyAccess:{type:'fullAccess'}};
const common={cwd,model:'test',modelProvider:'local',approvalsReviewer:'user'};
require('readline').createInterface({input:process.stdin}).on('line',line=>{
 const {method,id}=JSON.parse(line);
 // The initial subscription notification precedes the authoritative thread reply.
 if(method==='initialized'&&mode==='before')send({method:'account/updated',params:{}});
 if(mode==='online')sandbox.networkAccess=true;
 fs.appendFileSync(process.env.MATOU_CODEX_LOG,line+'\n');
 if(method==='initialize')send({id,result:{codexHome:cwd,platformFamily:'windows',platformOs:'windows',userAgent:mode==='older'?'test/0.169.0':'test/0.169.1'}});
 if(method==='thread/start')send({id,result:{...common,thread:{id:'t',cwd,cliVersion:'0.169.1',modelProvider:'local',turns:[]},sandbox,approvalPolicy:mode==='reverse'?'untrusted':'on-request',reasoningEffort:null}});
 if(method!=='thread/settings/update')return;
 if(mode==='reject')return send({id,error:{code:-1,message:'denied'}});
 const ack={id:mode==='wrong-id'?id+1:id,result:{}};
 if(mode==='after')send(ack);
 const settings={...common,effort:null,sandboxPolicy:sandbox,approvalPolicy:'untrusted'};
 if(mode.startsWith("plan")) {
   settings.approvalPolicy = mode==="plan-approval" ? "untrusted" : "on-request";
   settings.collaborationMode={mode:mode==="plan-wrong-mode"?"default":"plan",
     settings:{model:'test',reasoning_effort:mode==="plan-effort"?"high":null,developer_instructions:"native"}};
 }
 if(mode==='roots')delete sandbox.readOnlyAccess;
 if(mode==='network')sandbox.networkAccess=true;
 if(mode==='reviewer')settings.approvalsReviewer='auto_review';
 if(mode==='unchanged'||mode==='reverse')settings.approvalPolicy='on-request';
 if(mode==='revoked')send({method:'account/updated',params:{}});
 if(mode!=='missing')send({method:'thread/settings/updated',params:{threadId:mode==='wrong-thread'?'other':'t',threadSettings:settings}});
 if(mode!=='after')send(ack);
});"#).unwrap();
        let (mut a, meta) = ready(&f);
        if scenario != "unmanaged" {
            a.managed = CodexAdapter::managed(f.launch.clone(), f.spec.clone(), f.dir.clone()).0.managed;
        }
        let op = if scenario.starts_with("plan") {
            let mut modes = vec![json!({"mode":"plan","model":null})];
            if scenario != "plan-missing-exit" { modes.push(json!({"mode":"default","model":null})); }
            a.plan_presets = super::approval::has_plan_presets(&json!({"data":modes}));
            CheckedOperation::session_plan(meta, "op".into(), a.material_scope(), false)
        } else {
            CheckedOperation::permission(meta, "op".into(), a.material_scope(), a.permission_fact().unwrap())
        };
        let result = a.execute_checked(&op);
        let applied = matches!(scenario, "before" | "after" | "reverse" | "plan");
        assert_eq!(result.is_ok_and(|ack| ack.accepted() && ack.native_id() == Some("3")), applied, "{scenario}");
        assert_eq!(a.model_result(&op) == Some(OperationOutcome::Applied), applied, "{scenario}");
        if matches!(scenario, "unmanaged" | "older" | "online" | "plan-missing-exit") {
            assert_eq!(f.log().len(), 3);
        } else if scenario.starts_with("plan") {
            assert_eq!(f.log()[3..], [json!({"id":3,"method":"thread/settings/update",
                "params":{"threadId":"t","collaborationMode":{"mode":"plan","settings":{
                    "model":"test","reasoning_effort":null,"developer_instructions":null}}}})]);
        } else {
            let target = if scenario == "reverse" { "on-request" } else { "untrusted" };
            assert_eq!(f.log()[3..], [json!({"id":3,"method":"thread/settings/update",
                "params":{"threadId":"t","approvalPolicy":target}})]);
        }
    }
}
