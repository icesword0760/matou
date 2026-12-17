use super::super::ClaudeAdapter;
use super::{ClaudeLaunch, ClaudeOutbound, WriteJob, mpsc};
use crate::conversation::ConversationEvent;
use crate::conversation::{
    Adapter, CheckedAction, CheckedOperation, EventMeta, ProviderId, StartSpec,
};
use serde_json::{Value, json};
use std::{fs, time::Duration};

fn frames(dir: &tempfile::TempDir) -> Vec<Value> {
    fs::read_to_string(dir.path().join("wire"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn fixture_adapter(scenario: &str) -> (tempfile::TempDir, ClaudeAdapter, StartSpec) {
    fixture_card(scenario, "card")
}

fn fixture_card(scenario: &str, card: &str) -> (tempfile::TempDir, ClaudeAdapter, StartSpec) {
    let dir = tempfile::tempdir().unwrap();
    let mut launch = ClaudeLaunch {
        executable: "node".into(),
        args: vec![super::super::write_test_peer(dir.path())],
        inherit_env: false,
        env: [
            (
                "MATOU_FIXTURE_LOG".into(),
                dir.path().join("wire").into_os_string(),
            ),
            ("MATOU_FIXTURE_SCENARIO".into(), scenario.into()),
            (
                "CLAUDE_CONFIG_DIR".into(),
                dir.path().as_os_str().to_owned(),
            ),
            ("MATOU_FIXTURE_SETTING".into(), "fixture-setting".into()),
            (
                "ANTHROPIC_BASE_URL".into(),
                "https://fixture.invalid".into(),
            ),
            ("ANTHROPIC_AUTH_TOKEN".into(), "fixture-token".into()),
            ("ANTHROPIC_API_KEY".into(), "fixture-key".into()),
        ]
        .into(),
    };
    for key in ["PATH", "SystemRoot"] {
        if let Some(value) = std::env::var_os(key) {
            launch.env.insert(key.into(), value);
        }
    }
    let spec = StartSpec {
        provider: ProviderId::Claude,
        card_id: card.into(),
        generation: 3,
        cwd: dir.path().into(),
    };
    let adapter = ClaudeAdapter::new(launch, spec.clone())
        .with_timeouts(Duration::from_secs(2), Duration::from_millis(400));
    (dir, adapter, spec)
}

#[test]
fn mcp_prompt_tracks_the_actual_model_request_not_a_successful_zero_turn_result() {
    use crate::protocol::{CommandSource, Discovery, OperationOutcome};
    for scenario in ["good", "shadow", "changed", "failed", "stale"] {
        let (dir, mut adapter, meta, _) = start(&format!("checked-prompt-{scenario}"));
        let mut ticket = None;
        for _ in 0..50 {
            adapter.poll(Duration::from_millis(20)).unwrap();
            if let Some(Discovery::Ready(items)) = adapter.discovery(false).as_deref()
                && let Some(row) = items.iter().find(|e| e.source == CommandSource::McpPrompt)
                && row.skill_ticket.is_some()
            {
                assert_eq!(row.name, "mcp__garden__petal");
                assert!(!format!("{items:?}").contains("original"));
                ticket = row.skill_ticket.clone();
                break;
            }
        }
        let prompt = "/mcp__garden__petal green";
        let op = CheckedOperation::skill(meta, "choose".into(), "mcp".into(), "mcp__garden__petal".into(),
            ticket.expect("active endpoint"), prompt.into());
        let sent = adapter.execute_checked(&op).unwrap().accepted();
        assert_eq!(sent, !matches!(scenario, "shadow" | "changed"), "{scenario}");
        if !sent {
            if scenario == "shadow" { assert!(!frames(&dir).iter().any(|f| f["type"] == "user")); }
            continue;
        }
        assert_eq!(adapter.model_result(&op), None);
        let mut events = Vec::new();
        for _ in 0..50 {
            events.extend(adapter.poll(Duration::from_millis(20)).unwrap());
            if adapter.model_result(&op).is_some() { break; }
        }
        assert_eq!(adapter.model_result(&op), Some(match scenario {
            "good" => OperationOutcome::Accepted,
            "failed" => OperationOutcome::Rejected,
            _ => OperationOutcome::Unknown,
        }), "{scenario}");
        assert_eq!(events.iter().any(|e| matches!(&e.event, ConversationEvent::MessageDone { text, .. }
            if text == prompt)), scenario == "good");
        assert!(!format!("{events:?}").contains("private server error"));
    }
}

#[test]
fn plugin_reload_is_a_scoped_control_and_never_reinstates_a_revoked_catalog() {
    use crate::protocol::{CommandSource, Discovery};
    for scenario in ["good", "shadow", "revoked", "held", "partial"] {
        let (dir, mut adapter, meta, _) = start(&format!("checked-plugins-{scenario}"));
        let catalog = adapter.discovery(false).unwrap();
        let Discovery::Ready(entries) = catalog.as_ref() else { panic!() };
        let CommandSource::ClaudePlugins { ticket } = &entries[0].source else {
            assert_eq!(scenario, "shadow");
            continue;
        };
        assert_ne!(scenario, "shadow");
        refused(&mut adapter, &CheckedOperation::claude_plugins(meta.clone(), "old".into(), "stale".into()));
        let op = CheckedOperation::claude_plugins(meta, "reload".into(), ticket.clone());
        let res = adapter.execute_checked(&op);
        match scenario {
            "good" => assert!(res.unwrap().accepted()),
            "held" => assert!(!res.unwrap().accepted()),
            _ => assert_eq!(res.unwrap_err().code, "plugin_reload_unknown"),
        }
        let current = adapter.discovery(false).unwrap();
        let Discovery::Ready(entries) = current.as_ref() else { panic!() };
        assert_eq!(entries.iter().any(|r| r.name == "new-entry"), scenario == "good");
        if scenario == "revoked" { assert!(entries.is_empty()); }
        refused(&mut adapter, &op);
        let sent = frames(&dir);
        assert_eq!(sent.iter().filter(|f| f["request"]["subtype"] == "reload_plugins").count(), 1);
        assert!(!sent.iter().any(|f| f["type"] == "user"));
    }
}

#[test]
fn checked_skill_pins_the_file_and_requires_both_correlated_callbacks() {
    use crate::protocol::{CommandSource, Discovery};
    for scenario in ["good", "changed", "missing", "shadow", "revoked", "wrong", "old"] {
        let (dir, mut adapter, mut spec) = fixture_adapter(&format!("checked-skill-{scenario}"));
        #[cfg(unix)] { spec.cwd = dir.path().canonicalize().unwrap(); }
        let folder = spec.cwd.join(".claude/skills/petal77");
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("SKILL.md");
        let first = "---\nname: petal77\ndescription: QA petal\n---\nOriginal.";
        fs::write(&file, first).unwrap();
        adapter.start(spec).unwrap();
        let meta = adapter.poll(Duration::ZERO).unwrap()[0].meta.clone();
        let mut version = None;
        for _ in 0..60 {
            adapter.poll(Duration::from_millis(20)).unwrap();
            if let Some(Discovery::Ready(rows)) = adapter.discovery(false).as_deref()
                && let Some(row) = rows.iter().find(|row| row.source == CommandSource::Project)
            {
                version = row.skill_ticket.clone();
                break;
            }
        }
        let op = CheckedOperation::skill(meta, "choose".into(), "repo".into(), "petal77".into(),
            version.expect("project file verified"), "/petal77  qa_keep_226".into());
        if scenario == "changed" { fs::write(&file, first.replace("Original", "Modified")).unwrap(); }
        if scenario == "missing" { fs::remove_file(&file).unwrap(); }
        let receipt = adapter.execute_checked(&op).unwrap();
        assert_eq!(receipt.accepted(), scenario == "good", "{scenario}");
        let attempted = matches!(scenario, "good" | "wrong" | "old");
        let mut events = adapter.poll(Duration::ZERO).unwrap();
        // A write receipt is earlier than the peer's stdin read. Don't kill
        // the fixture until it has actually observed the callback response.
        if attempted {
            for _ in 0..50 {
                if frames(&dir).iter().any(|f| f["response"]["request_id"] == "expansion") { break; }
                events.extend(adapter.poll(Duration::from_millis(20)).unwrap());
            }
        }
        assert_eq!(events.iter().any(|e| matches!(&e.event, ConversationEvent::MessageDone { text, .. }
            if text == "/petal77 qa_keep_226")), scenario == "good");
        adapter.shutdown().unwrap();
        let sent = frames(&dir);
        assert_eq!(sent.iter().any(|frame| frame["type"] == "user"), attempted, "{scenario}");
        if attempted {
            let guard = sent.iter().find(|f| f["response"]["request_id"] == "expansion").expect(scenario);
            assert_eq!(guard["response"]["response"]["decision"] == "block", scenario != "good");
        }
    }
}

fn connect(scenario: &str) -> (tempfile::TempDir, ClaudeAdapter, String) {
    let (dir, mut adapter, spec) = fixture_adapter(scenario);
    adapter.start(spec).unwrap();
    let source = format!(
        "claude:initialize:{}",
        frames(&dir)[1]["request_id"].as_str().unwrap()
    );
    (dir, adapter, source)
}

fn start(scenario: &str) -> (tempfile::TempDir, ClaudeAdapter, EventMeta, String) {
    let (dir, mut adapter, source) = connect(scenario);
    let mut events = adapter.poll(Duration::ZERO).unwrap();
    let live = events[0].meta.clone();
    let expected = match scenario {
        "checked-pending" => 2,
        "checked-revoke" => 3,
        _ => 1,
    };
    for _ in 0..10 {
        if events.len() >= expected {
            break;
        }
        events.extend(adapter.poll(Duration::from_millis(100)).unwrap());
    }
    assert_eq!(events.len(), expected);
    (dir, adapter, live, source)
}

fn op(meta: &EventMeta, source: &str, model: &str) -> CheckedOperation {
    CheckedOperation::for_test(
        "local",
        meta.clone(),
        source,
        CheckedAction::ClaudeSetModel {
            model: model.into(),
        },
    )
}

#[test]
fn checked_model_correlates_one_control() {
    let (dir, mut adapter, live, source) = start("checked-ok");
    assert_eq!(adapter.model_source(), Some(source.as_str()));
    let ack = adapter
        .execute_checked(&op(&live, &source, "fixture-model"))
        .unwrap();
    assert!(ack.accepted());
    assert_eq!(ack.op_id(), "local");
    let id = ack.native_id().unwrap();
    adapter.shutdown().unwrap();
    let wire = frames(&dir);
    assert_eq!(wire.len(), 3);
    assert_ne!(wire[1]["request_id"], id);
    assert_eq!(
        wire[2],
        json!({"type":"control_request","request_id":id,"request":{"subtype":"set_model","model":"fixture-model"}})
    );
}

fn refused(adapter: &mut ClaudeAdapter, operation: &CheckedOperation) {
    assert_eq!(
        adapter.execute_checked(operation).unwrap_err().code,
        "unsupported"
    );
}

#[test]
fn checked_stop_rejects_stale_turns_and_waits_for_the_claude_result() {
    use crate::conversation::{SendInput, SendIntent};
    let (dir, mut adapter, meta, _) = start("interrupt-ack");
    adapter.send(SendInput {
        text: "hold".into(), attachments: vec![], intent: SendIntent::NewTurn,
    }).unwrap();
    let turn = adapter.poll(Duration::ZERO).unwrap().into_iter().find_map(|e| match e.event {
        ConversationEvent::TurnStarted { turn_id } => Some(turn_id), _ => None,
    }).unwrap();
    refused(&mut adapter, &CheckedOperation::turn(meta.clone(), "old".into(), "other".into(), None));
    refused(&mut adapter, &CheckedOperation::turn(meta.clone(), "guide".into(), turn.clone(), Some("wrong".into())));
    let stop = CheckedOperation::turn(meta, "stop".into(), turn.clone(), None);
    assert!(adapter.execute_checked(&stop).unwrap().accepted());
    assert!(adapter.poll(Duration::ZERO).unwrap().iter().any(|event|
        matches!(&event.event, ConversationEvent::TurnEnded { turn_id, .. } if *turn_id == turn)));
    refused(&mut adapter, &stop);
    adapter.shutdown().unwrap();
    assert_eq!(frames(&dir).iter().filter(|f| f["request"]["subtype"]=="interrupt").count(), 1);
}

#[test]
fn compact_requires_the_builtin_and_a_live_guard_even_after_a_late_reannouncement() {
    for scenario in ["checked-compact-shadow", "checked-compact-no-guard", "checked-compact-revoked"] {
        let (dir,mut adapter,live,_) = start(scenario);
        if scenario.ends_with("revoked") {
            for _ in 0..8 {
                adapter.poll(Duration::from_millis(25)).unwrap();
                if !adapter.supports_compact() { break; }
            }
        }
        assert!(!adapter.supports_compact(), "{scenario}");
        refused(&mut adapter, &CheckedOperation::claude_compact(live, "op".into(), None));
        adapter.shutdown().unwrap();
        assert!(!frames(&dir).iter().any(|frame| frame["type"] == "user"));
    }
}

#[test]
fn compact_correlates_the_command_boundary_and_result_and_blocks_a_prompt_fallback() {
    use crate::protocol::OperationOutcome::*;
    for (suffix, expected) in [
        ("ok", Applied), ("stale", Unknown), ("missing", Unknown),
        ("auto", Unknown), ("fallback", Rejected),
    ] {
        let (dir,mut adapter,live,_) = start(&format!("checked-compact-{suffix}"));
        assert!(adapter.supports_compact());
        let empty = CheckedOperation::claude_compact(live.clone(), "empty".into(), None);
        assert_eq!(adapter.execute_checked(&empty).unwrap_err().code, "no_history");
        adapter.resume(live.session_id).unwrap();
        let live = adapter.poll(Duration::ZERO).unwrap()[0].meta.clone();
        let op = CheckedOperation::claude_compact(live, "op".into(), Some("Keep the conclusion".into()));
        let ack = adapter.execute_checked(&op).unwrap();
        assert!(ack.accepted());
        assert!(adapter.model_result(&op).is_none());
        let mut boundaries = 0;
        for _ in 0..20 {
            let events = adapter.poll(Duration::from_millis(50)).unwrap();
            boundaries += events.iter().filter(|e| matches!(e.event, ConversationEvent::CompactionBoundary)).count();
            if adapter.model_result(&op).is_some() { break; }
        }
        assert_eq!(adapter.model_result(&op), Some(expected), "{suffix}");
        assert_eq!(boundaries, usize::from(expected == Applied));
        adapter.shutdown().unwrap();
        assert_eq!(frames(&dir).iter().filter(|frame| frame["type"] == "user").count(), 1);
    }
}

#[test]
fn commands_never_authorize_model_or_user_frames() {
    let (dir, mut adapter, live, source) = start("checked-ok");
    let names: Vec<_> = adapter
        .list_commands()
        .into_iter()
        .map(|item| item.name)
        .collect();
    assert_eq!(names, ["plugin:review", "review", "review"]);
    for name in names {
        refused(&mut adapter, &op(&live, "plugin-a", &name));
    }
    for model in [
        "plugin:review",
        "/review",
        "fixture-model extra",
        " fixture-model",
        "",
    ] {
        refused(&mut adapter, &op(&live, &source, model));
    }
    refused(&mut adapter, &op(&live, "unverified", "fixture-model"));
    barrier(&mut adapter, &dir, 2);
    adapter.resume(live.session_id.clone()).unwrap();
    let current = adapter.poll(Duration::ZERO).unwrap()[0].meta.clone();
    let wire = frames(&dir);
    assert_eq!(wire.len(), 5);
    let fresh = format!(
        "claude:initialize:{}",
        wire[4]["request_id"].as_str().unwrap()
    );
    refused(&mut adapter, &op(&live, &fresh, "fixture-model"));
    refused(&mut adapter, &op(&current, &source, "fixture-model"));
    adapter
        .execute_checked(&op(&current, &fresh, "fixture-model"))
        .unwrap();
    assert_eq!(frames(&dir).len(), 6);
    adapter.shutdown().unwrap();
    refused(&mut adapter, &op(&current, &fresh, "fixture-model"));
}

#[test]
fn ambiguous_and_invalid_catalog_values_write_nothing() {
    for (scenario, value) in [
        ("checked-duplicate", "fixture-model"),
        ("checked-invalid", "bad value"),
    ] {
        let (dir, mut adapter, live, source) = start(scenario);
        refused(&mut adapter, &op(&live, &source, value));
        barrier(&mut adapter, &dir, 2);
    }
}

#[test]
fn wrong_receipt_cannot_accept_a_rejected_or_unconfirmed_control() {
    for scenario in [
        "checked-error",
        "checked-timeout",
        "checked-foreign",
        "checked-type",
    ] {
        let (dir, mut adapter, live, source) = start(scenario);
        let result = adapter.execute_checked(&op(&live, &source, "fixture-model"));
        barrier(&mut adapter, &dir, 3);
        let wire = frames(&dir);
        assert_eq!(wire[2]["request"]["subtype"], "set_model");
        if scenario == "checked-error" {
            let ack = result.unwrap();
            assert!(!ack.accepted());
            assert_eq!(ack.native_id(), wire[2]["request_id"].as_str());
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.code, "delivery_unknown");
            assert!(!error.retryable);
            assert_eq!(
                adapter.model_source().is_some(),
                scenario == "checked-timeout"
            );
        }
    }
}

#[test]
fn pending_request_or_withdrawal_blocks_checked_writes() {
    for scenario in ["checked-pending", "checked-revoke"] {
        let (dir, mut adapter, live, source) = start(scenario);
        assert_eq!(
            adapter.model_source().is_none(),
            scenario == "checked-revoke"
        );
        refused(&mut adapter, &op(&live, &source, "fixture-model"));
        refused(&mut adapter, &op(&live, "plugin-a", "review"));
        barrier(&mut adapter, &dir, 2);
    }
}

// A test-only marker on the same FIFO proves that the peer recorded every
// earlier input before we inspect the log or terminate the process.
fn barrier(adapter: &mut ClaudeAdapter, dir: &tempfile::TempDir, expected: usize) {
    let process = adapter.test_process();
    process
        .write(&ClaudeOutbound::ControlRequest {
            request_id: "barrier".into(),
            request: json!({"subtype":"fixture_barrier"}),
        })
        .unwrap();
    let line = process.read(Duration::from_secs(2)).unwrap().unwrap();
    let reply: Value = serde_json::from_slice(&line).unwrap();
    assert_eq!(reply["response"]["request_id"], "barrier");
    let wire = frames(dir);
    assert_eq!(wire.len(), expected + 1);
    assert_eq!(wire[expected]["request"]["subtype"], "fixture_barrier");
}

#[test]
fn identity_conflict_quarantines_after_unknown_write() {
    let (dir, mut adapter, live, source) = start("checked-conflict");
    let error = adapter
        .execute_checked(&op(&live, &source, "fixture-model"))
        .unwrap_err();
    assert_eq!(error.code, "delivery_unknown");
    assert!(!error.retryable);
    assert!(adapter.model_source().is_none());
    assert_eq!(
        adapter.poll(Duration::ZERO).unwrap_err().code,
        "session_mismatch"
    );
    let next = CheckedOperation::for_test(
        "next",
        live,
        &source,
        CheckedAction::ClaudeSetModel {
            model: "fixture-model".into(),
        },
    );
    refused(&mut adapter, &next);
    assert!(
        adapter
            .send(crate::conversation::SendInput {
                text: "fixture input".into(),
                attachments: Vec::new(),
                intent: crate::conversation::SendIntent::NewTurn,
            })
            .is_err()
    );
    assert!(adapter.set_model("fixture-model").is_err());
    assert!(adapter.interrupt().is_err());
    barrier(&mut adapter, &dir, 3);
}

#[test]
fn early_approval_is_delivered_after_ready_and_foreign_frames_are_ignored() {
    let (dir, mut adapter, source) = connect("checked-early");
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert!(matches!(events[0].event, ConversationEvent::Ready));
    assert_eq!(events.len(), 2);
    assert!(
        matches!(&events[1].event,ConversationEvent::ApprovalRequested{request_id,..} if request_id=="req_permission")
    );
    refused(&mut adapter, &op(&events[0].meta, &source, "fixture-model"));
    barrier(&mut adapter, &dir, 2);
}

#[test]
fn early_cancel_preserves_order_and_releases_control() {
    let (_dir, mut adapter, source) = connect("checked-early-cancel");
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert_eq!(events.len(), 3);
    assert!(matches!(
        events[1].event,
        ConversationEvent::ApprovalRequested { .. }
    ));
    assert!(matches!(
        events[2].event,
        ConversationEvent::RequestResolved { .. }
    ));
    assert!(
        adapter
            .execute_checked(&op(&events[0].meta, &source, "fixture-model"))
            .unwrap()
            .accepted()
    );
}

#[test]
fn early_requires_action_blocks_control() {
    let (dir, mut adapter, live, source) = start("checked-busy");
    refused(&mut adapter, &op(&live, &source, "fixture-model"));
    barrier(&mut adapter, &dir, 2);
}

#[test]
fn queued_approval_is_seen_without_business_poll() {
    let (dir, mut adapter, source) = connect("checked-queued");
    let live = adapter.live_meta();
    // Stage the actual peer line in a prefilled receive queue, without routing it.
    let process = adapter.test_process();
    let line = process.stdout.recv_timeout(Duration::from_secs(2)).unwrap();
    let (sender, receiver) = mpsc::sync_channel(1);
    sender.send(line).unwrap();
    let original = std::mem::replace(&mut process.stdout, receiver);
    refused(&mut adapter, &op(&live, &source, "fixture-model"));
    adapter.test_process().stdout = original;
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert!(matches!(events[0].event, ConversationEvent::Ready));
    assert!(matches!(
        events[1].event,
        ConversationEvent::ApprovalRequested { .. }
    ));
    barrier(&mut adapter, &dir, 2);
}

#[test]
fn failed_enqueue_and_failed_receipt_are_distinct() {
    for queued in [false, true] {
        let (dir, mut adapter, live, source) = start("checked-ok");
        let (tx, rx) = mpsc::sync_channel::<WriteJob>(1);
        let original = std::mem::replace(&mut adapter.test_process().stdin, tx);
        let writer = if queued {
            Some(std::thread::spawn(move || drop(rx.recv().unwrap())))
        } else {
            drop(rx);
            None
        };
        let error = adapter
            .execute_checked(&op(&live, &source, "fixture-model"))
            .unwrap_err();
        if let Some(writer) = writer {
            writer.join().unwrap();
            assert_eq!(error.code, "delivery_unknown");
            assert!(!error.retryable);
        } else {
            assert_eq!(error.code, "write_not_queued");
        }
        adapter.test_process().stdin = original;
        barrier(&mut adapter, &dir, 2);
    }
}

#[test]
fn explicit_null_session_matches_omitted_session_on_legacy_controls() {
    let (_dir, mut adapter, live, source) = start("checked-null");
    adapter.set_model("fixture-model").unwrap();
    adapter.set_permission_mode("default").unwrap();
    adapter.interrupt().unwrap();
    assert!(
        adapter
            .execute_checked(&op(&live, &source, "fixture-model"))
            .unwrap()
            .accepted()
    );
}

#[test]
fn automatic_reply_enqueue_failure_cannot_undo_a_written_model_request() {
    let (dir, mut adapter, live, source) = start("checked-other-write");
    // Pass only M to the real pipe writer, including its original receipt.
    // Disconnect this proxy before the peer can prompt an automatic reply.
    let (tx, rx) = mpsc::sync_channel::<WriteJob>(1);
    let original = std::mem::replace(&mut adapter.test_process().stdin, tx);
    let proxy = std::thread::spawn(move || {
        let model = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(rx);
        original.send(model).unwrap();
        original
    });
    let error = adapter
        .execute_checked(&op(&live, &source, "fixture-model"))
        .unwrap_err();
    let process = adapter.test_process();
    process.stdin = proxy.join().unwrap();
    let line = process.read(Duration::from_secs(2)).unwrap().unwrap();
    let late: Value = serde_json::from_slice(&line).unwrap();
    barrier(&mut adapter, &dir, 3);
    let wire = frames(&dir);
    assert_eq!(wire[2]["request"]["subtype"], "set_model");
    assert_eq!(late["response"]["request_id"], wire[2]["request_id"]);
    assert_eq!(error.code, "delivery_unknown");
    assert!(!error.retryable);
}

#[test]
fn replayed_assistant_before_resume_ready_does_not_start_a_turn() {
    let (dir, mut adapter, live, _) = start("checked-history");
    adapter.resume(live.session_id).unwrap();
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert!(matches!(events[0].event, ConversationEvent::Ready));
    assert_eq!(events.len(), 1);
    let source = adapter.model_source().unwrap().to_owned();
    assert!(
        adapter
            .execute_checked(&op(&events[0].meta, &source, "fixture-model"))
            .unwrap()
            .accepted()
    );
    adapter
        .send(crate::conversation::SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: crate::conversation::SendIntent::NewTurn,
        })
        .unwrap();
    barrier(&mut adapter, &dir, 6);
    let wire = frames(&dir);
    assert_eq!(wire[4]["request"]["subtype"], "set_model");
    assert_eq!(wire[5]["type"], "user");
}

#[test]
fn live_assistant_before_resume_ready_still_blocks_control() {
    let (dir, mut adapter, live, _) = start("checked-live");
    adapter.resume(live.session_id).unwrap();
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert!(matches!(events[0].event, ConversationEvent::Ready));
    assert!(matches!(
        events[1].event,
        ConversationEvent::TurnStarted { .. }
    ));
    let source = adapter.model_source().unwrap().to_owned();
    refused(&mut adapter, &op(&events[0].meta, &source, "fixture-model"));
    barrier(&mut adapter, &dir, 4);
}

#[test]
fn native_material_transport_is_advertised() {
    let (_dir, a, _, _) = start("checked-material");
    assert!(a.supports_materials());
}

#[test]
fn checked_materials_revalidate_whole_batch_and_never_replay() {
    use crate::conversation::composer::materials::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    let (dir, mut a, live, _) = start("checked-material");
    let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
    let pdf = b"%PDF-1.4\n%%EOF";
    let path = dir.path().join("input.pdf");
    fs::write(&path, pdf).unwrap();
    let grant = |allowed: bool, bound: &EventMeta| {
        let mut ctx = Context {
            target: Target {
                user: "test".into(),
                workspace: "workspace".into(),
                card: bound.card_id.clone(),
                session: bound.session_id.clone(),
                account: "offline".into(),
                provider: bound.provider,
                label: "test".into(),
                route: "isolated".into(),
            },
            limits: Limits {
                mime: vec!["image/png".into(), "application/pdf".into()],
                bytes: 4096,
                count: 2,
                literal: true,
            },
            files: vec![Grant {
                selected: None,
                root: dir.path().into(),
                path: path.clone(),
                reference: true,
                attach: true,
            }],
        };
        let mut draft = MaterialDraft::default();
        for selection in [
            Selection::Clipboard(png.clone().into()),
            Selection::File(path.clone()),
        ] {
            draft.add(preview(&ctx, &selection, &[]).unwrap()).unwrap();
        }
        if !allowed {
            ctx.limits.mime.pop();
        }
        crate::owner::materials::fixture_write(bound, ctx, vec![], draft, vec![3, 6], "前后".into())
    };
    let make = |id: &str, allowed: bool, bound: &EventMeta| {
        let (write, revoke) = grant(allowed, bound);
        (
            CheckedOperation::materials(live.clone(), id.into(), write),
            revoke,
        )
    };
    let (revoked, revoke) = make("revoked", true, &live);
    revoke();
    let mut stale = live.clone();
    stale.generation += 1;
    for bound in [
        EventMeta {
            card_id: "other".into(),
            ..live.clone()
        },
        EventMeta {
            session_id: "other".into(),
            ..live.clone()
        },
        EventMeta {
            provider: ProviderId::Codex,
            ..live.clone()
        },
    ] {
        // Keep the original Claude draft, splice only the destination on the op.
        let (write, _) = grant(true, &live);
        let other = CheckedOperation::materials(bound.clone(), "wrong".into(), write);
        assert!(other.material_blocks(&bound).is_err());
        assert!(a.execute_checked(&other).is_err());
    }
    for op in [
        revoked,
        make("unsupported", false, &live).0,
        make("stale", true, &stale).0,
    ] {
        assert!(a.execute_checked(&op).is_err());
    }
    let (op, _) = make("send", true, &live);
    assert!(a.execute_checked(&op).unwrap().accepted());
    let mut ended = false;
    let mut sent = Vec::new();
    for _ in 0..10 {
        let batch = a.poll(Duration::from_millis(100)).unwrap();
        for e in &batch {
            if let ConversationEvent::MessageDone { role: crate::conversation::MessageRole::User, text, .. } = &e.event {
                sent.push(text.clone());
            }
        }
        if batch.iter().any(|e| matches!(e.event, ConversationEvent::TurnEnded { .. }))
        {
            ended = true;
            break;
        }
    }
    assert!(ended);
    assert_eq!(sent, ["前[图片]后[文档]"]);
    assert!(a.execute_checked(&op).is_err());
    let (next, _) = make("revoked-account", true, &live);
    let (tx, rx) = mpsc::sync_channel(1);
    tx.send(Ok(serde_json::to_vec(&json!({"type":"system","subtype":"status",
        "session_id":live.session_id,"account":{}})).unwrap())).unwrap();
    let original = std::mem::replace(&mut a.test_process().stdout, rx);
    assert!(a.execute_checked(&next).is_err());
    a.test_process().stdout = original;
    assert!(!a.supports_materials());
    a.shutdown().unwrap();
    let wire = frames(&dir);
    assert_eq!(wire.len(), 3);
    let blocks = &wire[2]["message"]["content"];
    for (i, bytes) in [(1, png.as_slice()), (3, pdf.as_slice())] {
        assert_eq!(
            STANDARD
                .decode(blocks[i]["source"]["data"].as_str().unwrap())
                .unwrap(),
            bytes
        );
    }
}

#[test]
fn resolved_model_requires_sequential_settings_readback() {
    use crate::protocol::OperationOutcome::*;
    for (scenario, expected) in [
        ("checked-model-ok", Applied),
        ("checked-model-mismatch", Mismatch),
        ("checked-model-missing", Unknown),
        ("checked-model-reject", Rejected),
    ] {
        let (dir, mut a, meta, _) = start(scenario);
        let w: &mut dyn Adapter = &mut a;
        w.refresh_model_options().unwrap();
        let menu = w.model_options().unwrap();
        assert_eq!(menu.current, "first-id");
        assert_eq!(menu.values, ["first-id", "second-id"]);
        let op = CheckedOperation::model(meta.clone(), "switch".into(), &menu, "second-id".into());
        let invalid =
            CheckedOperation::model(meta, "invalid".into(), &menu, "fixture-model".into());
        assert!(w.execute_checked(&invalid).is_err());
        assert_eq!(
            w.execute_checked(&op).unwrap().accepted(),
            expected != Rejected
        );
        assert_eq!(w.model_result(&op), Some(expected));
        assert!(w.execute_checked(&op).is_err());
        if expected == Applied {
            assert_eq!(w.model_options().unwrap().current, "second-id");
        } else if expected == Rejected {
            assert_eq!(w.model_options().unwrap().current, "first-id");
            assert_eq!(w.reasoning_options().unwrap().current, "low");
        }
        w.shutdown().unwrap();
        let wire = frames(&dir);
        assert_eq!(wire.len(), if expected == Rejected { 4 } else { 5 });
        assert_eq!(
            wire[3]["request"],
            json!({"subtype":"set_model","model":"fixture-model"})
        );
        if expected != Rejected {
            assert_eq!(wire[4]["request"]["subtype"], "get_settings");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires the local stream-json executable and macOS sandbox"]
fn offline_installed_claude_settings() {
    use crate::protocol::OperationOutcome::Applied;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().canonicalize().unwrap();
    let binary = std::env::var_os("MATOU_TEST_CLAUDE_BIN").unwrap();
    let profile = r#"(version 1)(allow default)(deny network*)(deny mach-lookup (global-name "com.apple.securityd"))(deny file-read* (regex #"^/Users/[^/]+/(Library/Keychains|\.codex|\.claude)"))"#;
    let launch = ClaudeLaunch {
        executable: "/usr/bin/sandbox-exec".into(),
        args: vec![
            "-p".into(),
            profile.into(),
            binary,
            "--bare".into(),
            "--no-session-persistence".into(),
        ],
        env: [
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), dir.clone().into_os_string()),
            ("TMPDIR".into(), dir.clone().into_os_string()),
            ("CLAUDE_CONFIG_DIR".into(), dir.clone().into_os_string()),
            (
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
                "1".into(),
            ),
        ]
        .into(),
        inherit_env: false,
    };
    let spec = StartSpec {
        card_id: "isolated".into(),
        generation: 1,
        provider: ProviderId::Claude,
        cwd: dir,
    };
    let mut other = ClaudeAdapter::new(launch.clone(), spec.clone());
    other.start(spec.clone()).unwrap();
    other.refresh_model_options().unwrap();
    let baseline = other.reasoning_options().unwrap().current;
    let settings = spec.cwd.join("settings.json");
    let before = fs::read(&settings).ok();
    let mut a = ClaudeAdapter::new(launch.clone(), spec.clone());
    a.start(spec.clone()).unwrap();
    let live = a.poll(Duration::ZERO).unwrap().remove(0).meta;
    a.refresh_model_options().unwrap();
    let options = a.reasoning_options().unwrap();
    let effort = options
        .values
        .iter()
        .find(|v| **v != options.current)
        .unwrap()
        .clone();
    let change = CheckedOperation::model(live.clone(), "effort".into(), &options, effort.clone());
    assert!(a.execute_checked(&change).unwrap().accepted());
    assert_eq!(a.model_result(&change), Some(Applied));
    assert_eq!(a.reasoning_options().unwrap().current, effort);
    other.refresh_model_options().unwrap();
    assert_eq!(other.reasoning_options().unwrap().current, baseline);
    other.shutdown().unwrap();
    let options = a.model_options().unwrap();
    let value = options
        .values
        .iter()
        .rev()
        .find(|v| **v != options.current)
        .unwrap()
        .clone();
    let op = CheckedOperation::model(live, "switch".into(), &options, value.clone());
    assert!(a.execute_checked(&op).unwrap().accepted());
    assert_eq!(a.model_result(&op), Some(Applied));
    assert_eq!(a.model_options().unwrap().current, value);
    a.shutdown().unwrap();
    assert!(fs::read(settings).ok() == before);
    let mut fresh = ClaudeAdapter::new(launch, spec.clone());
    fresh.start(spec).unwrap();
    fresh.refresh_model_options().unwrap();
    assert_eq!(fresh.reasoning_options().unwrap().current, baseline);
    fresh.shutdown().unwrap();
}

#[test]
fn effort_is_bound_to_the_declared_model_and_requires_both_fields() {
    use crate::protocol::OperationOutcome::*;
    for (scenario, expected) in [
        ("checked-model-ok", Applied),
        ("checked-model-ignore", Mismatch),
        ("checked-model-drift", Mismatch),
    ] {
        let (dir, mut a, live, _) = start(scenario);
        a.refresh_model_options().unwrap();
        let options = a.reasoning_options().unwrap();
        let make = |value: &str| {
            CheckedOperation::model(live.clone(), "effort".into(), &options, value.into())
        };
        for value in ["medium", "", "low", "permissions"] {
            refused(&mut a, &make(value));
        }
        let op = make("high");
        assert!(a.execute_checked(&op).unwrap().accepted());
        assert_eq!(a.model_result(&op), Some(expected));
        refused(&mut a, &op);
        a.shutdown().unwrap();
        assert_eq!(frames(&dir).len(), 5);
    }
}

#[test]
fn live_catalog_session_announcement_withdraws_initial_commands() {
    use crate::protocol::Discovery;
    let (_dir, mut adapter, _, _) = start("checked-revoke");
    assert_eq!(*adapter.discovery(false).unwrap(), Discovery::Ready(vec![]));
    adapter.shutdown().unwrap();
    assert!(adapter.discovery(false).is_none());
}

#[test]
fn worker_claude_natural_close_only_skips_idle_interrupt() {
    use crate::conversation::{ConversationWorker, EngineState, WorkerCommand, WorkerEvent};
    use crate::protocol::OperationOutcome;
    let timeout = Duration::from_secs(4);
    let mut counts = Vec::new();
    for case in [
        "fresh",
        "settings",
        "checked-model-missing",
        "checked-busy",
        "checked-early",
        "checked-background",
        "checked-unknown",
        "stop",
        "handoff",
    ] {
        let scenario = if case.starts_with("checked-") {
            case
        } else {
            "checked-model-wire"
        };
        // Worker ownership is process-wide. Other tests also exercise
        // a card called "card" concurrently.
        let (dir, adapter, spec) = fixture_card(scenario, &format!("claude-natural-close-{case}"));
        let (worker, events) =
            ConversationWorker::spawn(spec.card_id.clone(), ProviderId::Claude, Box::new(adapter));
        worker.send_command(WorkerCommand::Start(spec)).unwrap();
        let meta = loop {
            if let WorkerEvent::Envelope(event) = events.recv_timeout(timeout).unwrap()
                && matches!(event.event, ConversationEvent::Ready)
            {
                break event.meta;
            }
        };
        if matches!(case, "settings" | "checked-model-missing") {
            worker
                .refresh_models(meta.generation)
                .recv_timeout(timeout)
                .unwrap();
            let menu = worker.models.lock().unwrap().clone();
            assert!(menu.reasoning.is_some());
            let op = CheckedOperation::model(
                meta,
                "change".into(),
                menu.model.as_ref().unwrap(),
                "second-id".into(),
            );
            assert_eq!(
                worker.operation(op).unwrap().recv_timeout(timeout).unwrap(),
                if case == "settings" {
                    OperationOutcome::Applied
                } else {
                    OperationOutcome::Unknown
                }
            );
        }
        if case == "stop" {
            worker.send_command(WorkerCommand::Stop).unwrap();
            while events.recv_timeout(timeout).unwrap() != WorkerEvent::State(EngineState::Stopped)
            {
            }
        }
        if case == "handoff" {
            let (reply, drain) = worker.preflight_stop(None, true).unwrap();
            assert!(!reply.recv_timeout(timeout).unwrap().running);
            let drain = drain.unwrap();
            drain.drained.recv_timeout(timeout).unwrap().unwrap();
            drop(drain.close);
        }
        worker.shutdown().unwrap();
        let wire = frames(&dir);
        let count = |op: &str| {
            wire.iter()
                .filter(|v| v["request"]["subtype"] == op)
                .count()
        };
        assert_eq!(count("initialize"), 1);
        if case == "settings" {
            assert_eq!(count("set_model"), 1);
            assert!(count("get_settings") >= 2);
        }
        counts.push((case, count("interrupt")));
    }
    assert_eq!(
        counts,
        [
            ("fresh", 0),
            ("settings", 0),
            ("checked-model-missing", 1),
            ("checked-busy", 1),
            ("checked-early", 1),
            ("checked-background", 1),
            ("checked-unknown", 1),
            ("stop", 1),
            ("handoff", 1)
        ]
    );
}

#[test]
fn claude_close_after_unconfirmed_write_still_interrupts() {
    let (dir, mut adapter, live, source) = start("checked-timeout");
    assert_eq!(
        adapter
            .execute_checked(&op(&live, &source, "fixture-model"))
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    adapter.interrupt_before_close().unwrap();
    adapter.shutdown().unwrap();
    assert_eq!(
        frames(&dir)
            .iter()
            .filter(|frame| frame["request"]["subtype"] == "interrupt")
            .count(),
        1
    );
}

#[test]
fn running_claude_exposes_verified_options_but_refuses_checked_writes() {
    use crate::conversation::{SendInput, SendIntent};

    let (dir, mut adapter, live, _) = start("checked-model-wire");
    adapter.refresh_model_options().unwrap();
    let model = adapter.model_options().unwrap();
    let effort = adapter.reasoning_options().unwrap();
    let op = CheckedOperation::model(live, "switch".into(), &model, "second-id".into());
    adapter.send(SendInput {
        text: "hold-for-next-setting".into(),
        attachments: Vec::new(),
        intent: SendIntent::NewTurn,
    }).unwrap();
    assert_eq!(adapter.model_options().as_ref(), Some(&model));
    assert_eq!(adapter.reasoning_options().as_ref(), Some(&effort));
    assert!(adapter.execute_checked(&op).is_err());
    barrier(&mut adapter, &dir, 4);
    assert_eq!(frames(&dir)[3]["type"], "user");
    adapter.shutdown().unwrap();
}

#[test]
fn claude_status_during_approval_keeps_display_until_idle_but_revokes_writes() {
    use crate::conversation::{ConversationEvent, SendInput, SendIntent};
    use crate::protocol::{ClaudeMode, PermissionFact};
    for (field, mode) in [
        ("ordinary", Some(ClaudeMode::Plan)),
        ("permissionMode", Some(ClaudeMode::Default)),
        ("models", Some(ClaudeMode::Plan)),
        ("permission_mode", None),
        ("account", None),
        ("changedAccount", None),
        ("unknown", None),
        ("invalid", None),
        ("conflict", None),
        ("foreign", None),
    ] {
        let (dir, mut a, live, _) = start("checked-model-wire");
        a.refresh_model_options().unwrap();
        let model = a.model_options().unwrap();
        let effort = a.reasoning_options().unwrap();
        assert_eq!(a.permission_fact(), Some(PermissionFact::Claude(ClaudeMode::Plan)));
        let grant = a.material_scope();
        let old = CheckedOperation::model(live, "old".into(), &model, "second-id".into());
        a.send(SendInput {
            text: format!("hold-status-{field}"),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        }).unwrap();
        let observed = |a: &mut ClaudeAdapter, approval| {
            (0..20).any(|_| a.poll(Duration::from_millis(100)).unwrap().iter().any(|e| {
                matches!((&e.event, approval),
                    (ConversationEvent::ApprovalRequested { .. }, true)
                    | (ConversationEvent::TurnEnded { .. }, false))
            }))
        };
        assert!(observed(&mut a, true));
        let expected = mode.map(PermissionFact::Claude);
        assert_eq!(a.permission_fact(), expected, "{field} during approval");
        assert_eq!(a.material_scope() == grant, field == "ordinary", "{field}");
        assert!(a.execute_checked(&old).is_err());
        if field == "models" {
            assert!(a.model_options().is_none() && a.reasoning_options().is_none());
        } else {
            assert_eq!(a.model_options(), Some(model.clone()), "{field}");
            assert_eq!(a.reasoning_options(), Some(effort.clone()));
        }
        fs::write(dir.path().join("wire.complete"), b"done").unwrap();
        assert!(observed(&mut a, false));
        assert_eq!(a.permission_fact(), expected, "{field} after completion");
        if field == "ordinary" {
            assert_eq!(a.model_options(), Some(model));
            assert_eq!(frames(&dir).len(), 4, "no extra control requests");
            a.shutdown().unwrap();
            assert_eq!(a.permission_fact(), None);
            continue;
        }
        assert!(a.execute_checked(&old).is_err());
        if field == "models" {
            assert!(a.model_options().is_none() && a.reasoning_options().is_none());
        } else {
            let refreshed = a.model_options().unwrap();
            assert_eq!(refreshed.current, model.current);
            assert_ne!(refreshed.source, model.source);
            assert_ne!(a.reasoning_options().unwrap().source, effort.source);
            assert_eq!(frames(&dir).last().unwrap()["request"]["subtype"], "get_settings");
        }
        a.shutdown().unwrap();
    }
}

#[test]
fn permission_change_rechecks_card_generation_mode_and_authority_before_write() {
    use crate::protocol::{ClaudeMode, PermissionFact};
    let (dir, mut adapter, live, _) = start("checked-permission-early");
    let scope = adapter.material_scope();
    let current = PermissionFact::Claude(ClaudeMode::Default);
    let operation = |meta, scope: &str, from| {
        CheckedOperation::permission(meta, "choice".into(), scope.into(), from)
    };
    let mut stale = live.clone();
    stale.generation += 1;
    let mut wrong = live.clone();
    wrong.card_id.push('x');
    for op in [
        operation(stale, &scope, current),
        operation(wrong, &scope, current),
        operation(live.clone(), "expired", current),
        operation(live.clone(), &scope, PermissionFact::Claude(ClaudeMode::Plan)),
        operation(live.clone(), &scope, PermissionFact::Claude(ClaudeMode::BypassPermissions)),
    ] {
        refused(&mut adapter, &op);
    }
    assert_eq!(frames(&dir).len(), 2);
    let op = operation(live, &scope, current);
    assert!(adapter.execute_checked(&op).unwrap().accepted());
    refused(&mut adapter, &op);
    assert_eq!(frames(&dir).len(), 3);
    assert_eq!(frames(&dir)[2]["request"], json!({"subtype":"set_permission_mode", "mode":"plan"}));
    adapter.shutdown().unwrap();
}

#[test]
fn permission_send_drains_revocations_after_switch_and_resume() {
    use crate::conversation::{SendInput, SendIntent};
    for delta in [
        json!({"permissionMode":"bypassPermissions"}),
        json!({"account":{}}),
        json!({"permissionMode":null}),
        json!({}),
    ] {
        for resume in [false, true] {
            let (dir, mut a, live, _) = start("checked-permission-early");
            if resume {
                a.resume(live.session_id.clone()).unwrap();
            } else {
                let op = CheckedOperation::permission(
                    live.clone(),
                    "choice".into(),
                    a.material_scope(),
                    a.permission_fact().unwrap(),
                );
                assert!(a.execute_checked(&op).unwrap().accepted());
            }
            let mut frame = json!({"type":"system","subtype":"status","session_id":live.session_id,"status":null});
            frame
                .as_object_mut()
                .unwrap()
                .extend(delta.as_object().unwrap().clone());
            let (tx, rx) = mpsc::sync_channel(1);
            tx.send(Ok(serde_json::to_vec(&frame).unwrap())).unwrap();
            let original = std::mem::replace(&mut a.test_process().stdout, rx);
            let result = a.send(SendInput {
                text: "guarded".into(),
                attachments: vec![],
                intent: SendIntent::NewTurn,
            });
            let allowed = delta == json!({});
            if !allowed {
                // A later echo of the old mode cannot reinstate a revoked grant.
                let mode = if resume { "default" } else { "plan" };
                tx.send(Ok(serde_json::to_vec(
                    &json!({"type":"system","subtype":"status",
                    "session_id":live.session_id,"permissionMode":mode}),
                )
                .unwrap()))
                    .unwrap();
                a.poll(Duration::ZERO).unwrap();
                assert!(a.permission_fact().is_none());
            }
            a.test_process().stdout = original;
            assert_eq!(result.is_ok(), allowed, "{delta}, resume={resume}");
            if !allowed {
                assert!(!a.supports_materials());
                assert!(a.restore_facts().unwrap().permission.is_none());
                assert!(
                    a.send(SendInput {
                        text: "again".into(),
                        attachments: vec![],
                        intent: SendIntent::NewTurn
                    })
                    .is_err()
                );
                assert!(!frames(&dir).iter().any(|f| f["type"] == "user"));
            }
            a.shutdown().unwrap();
        }
    }
}
