use super::*;
use crate::conversation::{CheckedAction, CheckedOperation};
use serde_json::{Value, json};

fn spec() -> StartSpec {
    StartSpec {
        provider: ProviderId::Antigravity,
        card_id: "card".into(),
        generation: 7,
        cwd: std::env::current_dir().unwrap(),
    }
}

fn operation(meta: EventMeta, source: &str, id: &str, value: &str) -> CheckedOperation {
    CheckedOperation::for_test(
        "op",
        meta,
        source,
        CheckedAction::AntigravitySetConfig {
            option_id: id.into(),
            value: value.into(),
        },
    )
}

const PEER: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"),"/tests/fixtures/composer-acp.cjs"));

#[test]
fn checked_stop_only_cancels_the_current_acp_prompt() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("image-hold", log.path());
    adapter.send(SendInput { text: "hold".into(), attachments: vec![], intent: SendIntent::NewTurn }).unwrap();
    let turn = adapter.poll(MAX_POLL_WAIT).unwrap().into_iter().find_map(|e| match e.event {
        ConversationEvent::TurnStarted { turn_id } => Some(turn_id), _ => None,
    }).unwrap();
    let stale = CheckedOperation::turn(meta.clone(), "stale".into(), "prior".into(), None);
    assert!(adapter.execute_checked(&stale).is_err());
    let stop = CheckedOperation::turn(meta, "stop".into(), turn.clone(), None);
    assert!(adapter.execute_checked(&stop).unwrap().accepted());
    assert!(adapter.poll(Duration::ZERO).unwrap().iter().any(|event|
        matches!(&event.event, ConversationEvent::TurnEnded { turn_id, .. } if *turn_id == turn)));
    assert!(adapter.execute_checked(&stop).is_err());
    adapter.shutdown().unwrap();
    assert_eq!(std::fs::read_to_string(log.path()).unwrap().matches("session/cancel").count(), 1);
}

fn connected(mode: &str, log: &std::path::Path) -> (AntigravityAdapter, EventMeta) {
    let launch = AcpAgent::from_args(["node", "-e", PEER, log.to_str().unwrap(), mode]).unwrap();
    let mut adapter = AntigravityAdapter::new(launch, spec());
    adapter.start(spec()).unwrap();
    let meta = wait_for_catalog(&mut adapter, mode);
    (adapter, meta)
}

fn wait_for_catalog(adapter: &mut AntigravityAdapter, mode: &str) -> EventMeta {
    let mut meta = None;
    let mut pending = false;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        for event in adapter.poll(MAX_POLL_WAIT).unwrap() {
            pending |= matches!(event.event, ConversationEvent::ApprovalRequested { .. });
            meta = Some(event.meta);
        }
        if adapter
            .take_diagnostics()
            .iter()
            .any(|d| d.params["update"]["sessionUpdate"] == "fixture_barrier")
        {
            break;
        }
        assert!(Instant::now() < deadline);
    }
    assert_eq!(pending, matches!(mode, "pending" | "image-pending"));
    meta.unwrap()
}

#[test]
fn malformed_replacement_revokes_commands() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (adapter, _) = connected("commands", log.path());
    assert!(adapter.list_commands().is_empty());
}

#[test]
fn acp_settings_replace_the_menu_without_replaying_the_previous_choice() {
    use crate::protocol::OperationOutcome::*;
    for mode in ["choice-before", "choice-after", "choice-model-drift", "choice-mode-drift", "choice-revocation"] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut a, meta) = connected(mode, log.path());
        let effort = a.reasoning_options().unwrap();
        let old = CheckedOperation::model(meta.clone(), "effort".into(), &effort, "high".into());
        let select = |a: &mut AntigravityAdapter, op: &CheckedOperation| {
            a.execute_checked(op).unwrap();
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                a.poll(MAX_POLL_WAIT).unwrap();
                if a.take_diagnostics().iter().any(|d| d.params["update"]["sessionUpdate"] == "finished") {
                    return a.model_result(op);
                }
                assert!(Instant::now() < deadline);
            }
        };
        let result = select(&mut a, &old);
        if matches!(mode, "choice-before" | "choice-after") {
            assert_eq!(result, Some(Applied));
            assert_eq!(a.reasoning_options().unwrap().current, "high");
            let models = a.model_options().unwrap();
            let new = CheckedOperation::model(meta.clone(), "model".into(), &models, "b".into());
            assert_eq!(select(&mut a, &new), Some(Applied));
            assert_eq!(a.reasoning_options().unwrap().values, ["low"]);
            assert_eq!(a.model_options().unwrap().current, "b");
            assert_eq!(a.restore_facts().unwrap().effort.as_deref(), Some("low"));
            let stale = CheckedOperation::model(meta.clone(), "stale".into(), &models, "a".into());
            assert!(a.execute_checked(&stale).is_err());
        } else {
            assert_eq!(result, Some(Unknown), "{mode}");
            assert!(a.model_options().is_none());
            assert!(a.send(next_turn()).is_err());
        }
        assert!(a.execute_checked(&old).is_err());
        a.shutdown().unwrap();
        let lines = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(lines.lines().count(), if result == Some(Applied) { 2 } else { 1 });
        assert_eq!(serde_json::from_str::<Value>(lines.lines().next().unwrap()).unwrap()
            ["params"]["configId"], "thought_level");
    }
}

#[test]
fn checked_model_uses_one_correlated_control() {
    for mode in ["ok", "wrong", "reject"] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut adapter, meta) = connected(mode, log.path());
        let op = operation(
            meta,
            &adapter.session.as_ref().unwrap().source,
            "model",
            "b",
        );
        let ack = adapter.execute_checked(&op).unwrap();
        assert!(!ack.accepted());
        assert_eq!(ack.op_id(), "op");
        let deadline = Instant::now() + Duration::from_secs(4);
        while matches!(
            adapter.config_status(),
            Some((_, _, ConfigOutcome::Pending | ConfigOutcome::Unknown))
        ) {
            adapter.poll(MAX_POLL_WAIT).unwrap();
            assert!(Instant::now() < deadline);
        }
        let recorded = adapter.config_status().unwrap().1.unwrap().to_owned();
        assert_eq!(
            adapter.config_status(),
            Some((
                "op",
                Some(recorded.as_str()),
                match mode {
                    "ok" => ConfigOutcome::Effective("b".into()),
                    "wrong" => ConfigOutcome::Effective("a".into()),
                    _ => ConfigOutcome::Rejected,
                }
            ))
        );
        assert!(adapter.execute_checked(&op).is_err());
        adapter.shutdown().unwrap();
        let frame: Value =
            serde_json::from_str(&std::fs::read_to_string(log.path()).unwrap()).unwrap();
        assert_eq!(frame["method"], "session/set_config_option");
        assert_eq!(
            frame["params"],
            json!({"sessionId":"s","configId":"model","value":"b"})
        );
        let native = &frame["id"];
        assert_eq!(
            recorded,
            native
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| native.to_string())
        );
    }
}

#[test]
fn revoked_or_ambiguous_selection_never_writes() {
    let mut previous = String::new();
    for mode in [
        "ok",
        "ok",
        "refresh",
        "pending",
        "duplicate",
        "duplicate-value",
        "broken",
        "ambiguous",
        "unknown",
        "replace",
    ] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut adapter, meta) = connected(mode, log.path());
        let source = adapter.session.as_ref().unwrap().source.clone();
        if mode == "replace" {
            let commands = adapter.list_commands();
            assert_eq!(commands.len(), 1);
            assert_eq!(commands[0].name, "new");
            assert_eq!(adapter.model_options().unwrap().current, "a");
        }
        let mut old = meta.clone();
        old.generation -= 1;
        let mut cases = vec![
            operation(old, &source, "model", "b"),
            operation(meta.clone(), &previous, "model", "b"),
            operation(meta.clone(), &source, "model", "unknown"),
            operation(meta.clone(), &source, "model", " "),
            operation(meta.clone(), &source, "permissions", "b"),
            operation(meta.clone(), &source, "thought_level", "b"),
            operation(meta.clone(), &source, "unknown", "b"),
        ];
        if !matches!(mode, "ok" | "replace") {
            cases.push(operation(meta, &source, "model", "b"));
        }
        for op in cases {
            assert_eq!(
                adapter.execute_checked(&op).unwrap_err().code,
                "unsupported",
                "{mode}"
            );
        }
        previous = source;
        adapter.shutdown().unwrap();
        assert_eq!(log.as_file().metadata().unwrap().len(), 0, "{mode}");
    }
}

fn next_turn() -> SendInput {
    SendInput {
        text: "continue".into(),
        attachments: vec![],
        intent: SendIntent::NewTurn,
    }
}

#[test]
fn unresolved_publication_blocks_next_turn_but_not_exit() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("hold", log.path());
    let op = operation(
        meta,
        &adapter.session.as_ref().unwrap().source,
        "model",
        "b",
    );
    let ack = adapter.execute_checked(&op).unwrap();
    assert!(matches!(
        adapter.config_status(),
        Some(("op", _, ConfigOutcome::Pending))
    ));
    let sent = adapter.send(next_turn());
    let deadline = Instant::now() + Duration::from_secs(4);
    while log.as_file().metadata().unwrap().len() == 0 {
        adapter.poll(Duration::from_millis(5)).unwrap();
        assert!(Instant::now() < deadline);
    }
    assert!(matches!(
        adapter.config_status(),
        Some(("op", Some(_), ConfigOutcome::Pending))
    ));
    adapter.shutdown().unwrap();
    assert!(sent.is_err());
    assert_eq!(
        std::fs::read_to_string(log.path()).unwrap().lines().count(),
        1
    );
    assert_eq!(adapter.resume("s".into()).unwrap(), "s");
    adapter.poll(MAX_POLL_WAIT).unwrap();
    assert!(adapter.config_status().is_none());
    assert_eq!(
        adapter
            .session
            .as_ref()
            .unwrap()
            .settings
            .as_ref()
            .unwrap()
            .model
            .current,
        "a"
    );
    assert!(adapter.execute_checked(&op).is_err());
    assert!(adapter.send(next_turn()).unwrap().accepted);
    assert!(!ack.accepted());
    assert!(ack.native_id().is_none());
}

#[test]
fn unrelated_update_does_not_revoke_selection() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("foreign", log.path());
    let op = operation(
        meta,
        &adapter.session.as_ref().unwrap().source,
        "model",
        "b",
    );
    let ack = adapter.execute_checked(&op).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while !matches!(
        adapter.config_status(),
        Some((_, _, ConfigOutcome::Effective(_)))
    ) {
        adapter.poll(MAX_POLL_WAIT).unwrap();
        assert!(Instant::now() < deadline);
    }
    assert!(!ack.accepted());
    assert!(
        matches!(adapter.config_status(),Some(("op",Some(_),ConfigOutcome::Effective(v))) if v=="b")
    );
    assert!(adapter.send(next_turn()).unwrap().accepted);
}

#[test]
fn reservation_is_not_acceptance_on_disconnect() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("eof", log.path());
    let op = operation(
        meta,
        &adapter.session.as_ref().unwrap().source,
        "model",
        "b",
    );
    let ack = adapter.execute_checked(&op).unwrap();
    assert!(ack.native_id().is_none());
    let deadline = Instant::now() + Duration::from_secs(4);
    while adapter.poll(MAX_POLL_WAIT).is_ok() {
        assert!(Instant::now() < deadline);
    }
    assert!(!ack.accepted());
    assert!(matches!(
        adapter.config_status(),
        Some(("op", Some(_), ConfigOutcome::Unknown))
    ));
    assert!(adapter.send(next_turn()).is_err());
    adapter.shutdown().unwrap();
}

#[test]
fn revocation_wins_on_either_side_of_response() {
    for mode in ["before", "after"] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut adapter, meta) = connected(mode, log.path());
        let op = operation(
            meta,
            &adapter.session.as_ref().unwrap().source,
            "model",
            "b",
        );
        let ack = adapter.execute_checked(&op).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            adapter.poll(MAX_POLL_WAIT).unwrap();
            if adapter
                .take_diagnostics()
                .iter()
                .any(|d| d.params["update"]["sessionUpdate"] == "finished")
            {
                break;
            }
            assert!(Instant::now() < deadline);
        }
        assert!(!ack.accepted());
        assert!(matches!(
            adapter.config_status(),
            Some(("op", Some(_), ConfigOutcome::Unknown))
        ));
        assert!(adapter.send(next_turn()).is_err());
        assert_eq!(
            std::fs::read_to_string(log.path()).unwrap().lines().count(),
            1
        );
    }
}

// Hold the real SDK events at the adapter boundary until dispatch has seen
// the revocation. Requeue in order, leaving the update beyond one poll batch.
#[test]
fn writer_checks_revocation_beyond_poll_batch() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let launch =
        AcpAgent::from_args(["node", "-e", PEER, log.path().to_str().unwrap(), "backlog"]).unwrap();
    let mut adapter = AntigravityAdapter::new(launch, spec());
    adapter.start(spec()).unwrap();
    let (tx, rx) = mpsc::channel();
    let worker = adapter.worker.as_mut().unwrap();
    loop {
        let event = worker.events.recv_timeout(Duration::from_secs(4)).unwrap();
        let done = matches!(&event,WireEvent::Notification(m, _) if m.params()["update"]["sessionUpdate"]=="fixture_barrier");
        tx.send(event).unwrap();
        if done {
            break;
        }
    }
    let real_events = std::mem::replace(&mut worker.events, rx);
    let meta = adapter.session.as_ref().unwrap().meta.clone();
    let mut command = hold_config(&mut adapter, meta);
    let BridgeCommand::Configure { expires, .. } = &mut command else {
        panic!()
    };
    // Keep the deadline beyond the entire observation window: only revocation
    // can explain a refusal in this test.
    let valid_until = Instant::now() + Duration::from_secs(30);
    *expires = valid_until;
    adapter.queue(command).unwrap();
    let held = std::mem::replace(&mut adapter.worker.as_mut().unwrap().events, real_events);
    assert!(held.try_iter().any(|e| matches!(e,WireEvent::Notification(m, _) if m.params()["update"]["sessionUpdate"]=="config_option_update")));
    let deadline = Instant::now() + Duration::from_secs(4);
    while adapter.config_status() != Some(("op", None, ConfigOutcome::NotSent)) {
        adapter.poll(MAX_POLL_WAIT).unwrap();
        assert!(Instant::now() < deadline);
    }
    assert!(Instant::now() < valid_until);
    adapter.shutdown().unwrap();
    assert_eq!(log.as_file().metadata().unwrap().len(), 0);
}

#[test]
fn local_publication_error_is_not_peer_rejection() {
    assert_eq!(
        config_response(Err(AcpError::internal_error()), "s", "model"),
        ConfigOutcome::Unknown
    );
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("bad-session", log.path());
    let op = operation(
        meta,
        &adapter.session.as_ref().unwrap().source,
        "model",
        "b",
    );
    let ack = adapter.execute_checked(&op).unwrap();
    wait_finished(&mut adapter);
    assert_eq!(
        adapter
            .session
            .as_ref()
            .unwrap()
            .config
            .as_ref()
            .unwrap()
            .outcome,
        ConfigOutcome::Unknown
    );
    assert!(!ack.accepted());
    assert!(matches!(
        adapter.config_status(),
        Some(("op", Some(_), ConfigOutcome::Unknown))
    ));
    assert!(adapter.send(next_turn()).is_err());
    adapter.shutdown().unwrap();
    assert!(adapter.config_status().is_none());
}

#[test]
fn delayed_local_dispatch_retains_late_native_id_without_retry() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("ok", log.path());
    let mut command = hold_config(&mut adapter, meta);
    assert_eq!(
        adapter.config_status(),
        Some(("op", None, ConfigOutcome::Pending))
    );
    assert!(adapter.send(next_turn()).is_err());
    let BridgeCommand::Configure { expires, .. } = &mut command else {
        panic!()
    };
    *expires = Instant::now() + Duration::from_secs(4);
    adapter.queue(command).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while !matches!(
        adapter.config_status(),
        Some(("op", Some(_), ConfigOutcome::Effective(_)))
    ) {
        adapter.poll(MAX_POLL_WAIT).unwrap();
        assert!(Instant::now() < deadline);
    }
    let frame: Value = serde_json::from_str(&std::fs::read_to_string(log.path()).unwrap()).unwrap();
    assert_eq!(frame["method"], "session/set_config_option");
    assert_eq!(adapter.config_status().unwrap().1, frame["id"].as_str());
    assert!(adapter.send(next_turn()).unwrap().accepted);
}

#[test]
fn closed_local_queue_does_not_claim_acceptance() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("ok", log.path());
    let op = operation(
        meta,
        &adapter.session.as_ref().unwrap().source,
        "model",
        "b",
    );
    let (closed, receiver) = async_channel::bounded(1);
    drop(receiver);
    let writer = std::mem::replace(&mut adapter.worker.as_mut().unwrap().commands, closed);
    assert_eq!(
        adapter.execute_checked(&op).unwrap_err().code,
        "worker_gone"
    );
    assert!(adapter.config_status().is_none());
    adapter.worker.as_mut().unwrap().commands = writer;
    adapter.shutdown().unwrap();
    assert_eq!(log.as_file().metadata().unwrap().len(), 0);
}

fn hold_config(adapter: &mut AntigravityAdapter, meta: EventMeta) -> BridgeCommand {
    let op = operation(
        meta,
        &adapter.session.as_ref().unwrap().source,
        "model",
        "b",
    );
    let (tx, rx) = async_channel::bounded(1);
    let original = std::mem::replace(&mut adapter.worker.as_mut().unwrap().commands, tx);
    let ack = adapter.execute_checked(&op).unwrap();
    assert!(!ack.accepted());
    adapter.worker.as_mut().unwrap().commands = original;
    rx.try_recv().unwrap()
}

fn release_and_drain(adapter: &mut AntigravityAdapter, mut command: BridgeCommand, expired: bool) {
    let BridgeCommand::Configure { expires, .. } = &mut command else {
        panic!()
    };
    *expires = if expired {
        Instant::now()
    } else {
        Instant::now() + Duration::from_secs(4)
    };
    let worker = adapter.worker.as_ref().unwrap();
    worker.commands.try_send(command).unwrap();
    wait_for_config_event(adapter);
}

fn wait_for_config_event(adapter: &mut AntigravityAdapter) {
    let worker = adapter.worker.as_ref().unwrap();
    // Wait for the original writer to process the command, even though
    // generation changes deliberately stop normal polling of that worker.
    let event = worker.receive(Duration::from_secs(4)).unwrap();
    assert!(matches!(&event, WireEvent::ConfigNotSent(id) if id == "op"));
    adapter.route(event, &mut vec![]).unwrap();
}

#[test]
fn generation_change_cancels_unclaimed_write() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("hold", log.path());
    let command = hold_config(&mut adapter, meta);
    adapter.set_generation(8);
    assert_eq!(
        adapter.config_status(),
        Some(("op", None, ConfigOutcome::NotSent))
    );
    release_and_drain(&mut adapter, command, false);
    assert_eq!(
        adapter.config_status(),
        Some(("op", None, ConfigOutcome::NotSent))
    );
    assert_eq!(log.as_file().metadata().unwrap().len(), 0);
}

#[test]
fn late_expiry_unlocks_input() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("hold", log.path());
    let command = hold_config(&mut adapter, meta);
    adapter
        .route(WireEvent::ConfigNotSent("other".into()), &mut vec![])
        .unwrap();
    assert_eq!(
        adapter.config_status(),
        Some(("op", None, ConfigOutcome::Pending))
    );
    release_and_drain(&mut adapter, command, true);
    assert_eq!(
        adapter.config_status(),
        Some(("op", None, ConfigOutcome::NotSent))
    );
    assert_eq!(log.as_file().metadata().unwrap().len(), 0);
    adapter
        .session
        .as_ref()
        .unwrap()
        .revoked
        .store(true, Ordering::Release);
    assert_eq!(
        adapter.config_status(),
        Some(("op", None, ConfigOutcome::NotSent))
    );
    assert!(adapter.send(next_turn()).is_ok());
}

fn wait_finished(adapter: &mut AntigravityAdapter) {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        adapter.poll(MAX_POLL_WAIT).unwrap();
        if adapter
            .take_diagnostics()
            .iter()
            .any(|d| d.params["update"]["sessionUpdate"] == "finished")
        {
            return;
        }
        assert!(Instant::now() < deadline);
    }
}

#[test]
fn command_refresh_preserves_config_result_in_both_orders() {
    for mode in [
        "config-reject-first",
        "config-reject-last",
        "catalog-reject-first",
        "catalog-reject-last",
        "catalog-effective-last",
        "catalog-effective-first",
    ] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut adapter, meta) = connected(mode, log.path());
        let op = operation(
            meta,
            &adapter.session.as_ref().unwrap().source,
            "model",
            "b",
        );
        adapter.execute_checked(&op).unwrap();
        wait_finished(&mut adapter);
        let expected = if mode.contains("reject") {
            ConfigOutcome::Rejected
        } else {
            ConfigOutcome::Effective("b".into())
        };
        assert_eq!(adapter.config_status().unwrap().2, expected, "{mode}");
        assert!(adapter.send(next_turn()).is_ok());
    }
}

#[test]
fn pending_config_allows_permission_and_form_responses() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("answers", log.path());
    let op = operation(
        meta,
        &adapter.session.as_ref().unwrap().source,
        "model",
        "b",
    );
    adapter.execute_checked(&op).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        for event in adapter.poll(MAX_POLL_WAIT).unwrap() {
            assert!(matches!(
                adapter.config_status(),
                Some(("op", Some(_), ConfigOutcome::Pending))
            ));
            match event.event {
                ConversationEvent::ApprovalRequested { request_id, .. } => adapter
                    .answer_approval(
                        &event.meta,
                        &request_id,
                        ApprovalDecision::Allow {
                            option_id: "yes".into(),
                            updated_input: None,
                        },
                    )
                    .unwrap(),
                ConversationEvent::QuestionRequested { request_id, .. } => adapter
                    .answer_question(
                        &event.meta,
                        &request_id,
                        vec![QuestionAnswer {
                            question_id: "note".into(),
                            selected_option_ids: vec![],
                            free_text: Some("answer".into()),
                        }],
                    )
                    .unwrap(),
                _ => {}
            }
        }
        if adapter
            .take_diagnostics()
            .iter()
            .any(|d| d.params["update"]["sessionUpdate"] == "finished")
        {
            break;
        }
        assert!(Instant::now() < deadline);
    }
    assert!(adapter.send(next_turn()).is_err());
    let lines = std::fs::read_to_string(log.path()).unwrap();
    let frames: Vec<Value> = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["method"], "session/set_config_option");
    assert!(
        frames
            .iter()
            .any(|f| f["id"] == 91 && f["result"]["outcome"]["optionId"] == "yes")
    );
    assert!(
        frames
            .iter()
            .any(|f| f["id"] == 92 && f["result"]["content"]["note"] == "answer")
    );
}

#[test]
fn generation_change_after_wire_write_is_not_proof_of_non_delivery() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("hold", log.path());
    let op = operation(
        meta,
        &adapter.session.as_ref().unwrap().source,
        "model",
        "b",
    );
    adapter.execute_checked(&op).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while log.as_file().metadata().unwrap().len() == 0 {
        adapter.poll(Duration::from_millis(5)).unwrap();
        assert!(Instant::now() < deadline);
    }
    adapter.set_generation(8);
    assert!(matches!(
        adapter.config_status(),
        Some(("op", Some(_), ConfigOutcome::Unknown))
    ));
}

#[test]
fn config_expires_after_preparation_at_claim() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("ok", log.path());
    let mut command = hold_config(&mut adapter, meta);
    let BridgeCommand::Configure {
        ticket, expires, ..
    } = &mut command
    else {
        panic!()
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    *expires = deadline;
    // The real dequeue is early. Advance only the final claim clock to expiry.
    ticket.claim_time.set(deadline).unwrap();
    let ticket = ticket.clone();
    adapter.queue(command).unwrap();
    wait_for_config_event(&mut adapter);
    assert!(Instant::now() < deadline);
    assert!(!ticket.unclaimed.load(Ordering::Acquire));
    assert_eq!(
        adapter.config_status(),
        Some(("op", None, ConfigOutcome::NotSent))
    );
    adapter.shutdown().unwrap();
    assert_eq!(log.as_file().metadata().unwrap().len(), 0);
}

#[test]
fn images_follow_only_the_current_handshake() {
    let log = tempfile::NamedTempFile::new().unwrap();
    for mode in ["ok", "image-off", "image-on"] {
        let (mut adapter, _) = connected(mode, log.path());
        assert_eq!(adapter.supports_materials(), mode == "image-on");
        adapter.shutdown().unwrap();
        assert!(!adapter.supports_materials());
    }
    assert_eq!(log.as_file().metadata().unwrap().len(), 0);
}

mod images;

#[test]
fn usage_projection_from_prompt_and_context() {
    for mode in ["usage-none", "usage-final", "usage-context"] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut adapter, _) = connected(mode, log.path());
        adapter.send(next_turn()).unwrap();
        let mut usage = vec![];
        let mut messages = vec![];
        let deadline = Instant::now() + Duration::from_secs(4);
        while messages.len() < 2 {
            for frame in adapter.poll(MAX_POLL_WAIT).unwrap() {
                let value = serde_json::to_value(&frame.event).unwrap();
                if value.get("UsageUpdated").is_some() || value.get("ContextUsageUpdated").is_some()
                {
                    usage.push(value);
                }
                if let ConversationEvent::MessageDone {
                    role: crate::conversation::MessageRole::Assistant,
                    text,
                    ..
                } = frame.event
                {
                    messages.push(text);
                }
            }
            assert!(Instant::now() < deadline);
        }
        adapter.shutdown().unwrap();
        assert_eq!(messages, ["ab", "background"]);
        match mode {
            "usage-none" => assert!(usage.is_empty()),
            "usage-final" => assert_eq!(
                usage,
                [json!({"UsageUpdated":{"input_tokens":120,"output_tokens":7}})]
            ),
            _ => assert_eq!(
                usage,
                [json!({"ContextUsageUpdated":{"used":53000,"size":200000}})]
            ),
        }
    }
}

fn test_session() -> Session {
    use super::super::protocol::OpenKind;
    Session::new(
        &spec(),
        OpenedSession {
            facts: crate::conversation::restore::RestoreFacts::ag(&serde_json::Value::Null),
            id: "s".into(),
            kind: OpenKind::Load,
            mode_selectable: false,
            auto_available: false,
            available_modes: Vec::new(),
            revoked: Arc::default(),
            settings: None,
        },
        History::default(),
    )
}

#[test]
fn plan_authority_requires_a_single_builtin_and_current_revision() {
    use crate::protocol::{CommandSource, Discovery};
    let mut s = test_session();
    s.opened(&mut Vec::new());
    let native = json!({"name":"plan","description":"Plan carefully before executing a task."});
    let update = json!({"availableCommands":[native.clone()]});
    assert!(s.update_commands(&update, Some((ServerBuild::V1_5_27, 7))));
    assert!(matches!(&*s.discovery, Discovery::Ready(items)
        if items.len() == 1 && items[0].source == CommandSource::AntigravityPlan { revision: 7 }));
    for (event, revision) in [
        (update, None),
        (json!({"availableCommands":[native,{"name":"/Plan","description":"Project skill"}]}), Some(8)),
        (json!({"availableCommands":[{"name":"plan","description":"Plan your day"}]}), Some(9)),
    ] {
        s.update_commands(&event, revision.map(|r| (ServerBuild::V1_5_27, r)));
        assert!(!matches!(&*s.discovery, Discovery::Ready(items)
            if items.iter().any(|item| matches!(item.source, CommandSource::AntigravityPlan { .. }))));
    }
}

#[test]
fn usage_requires_native_support_and_never_creates_a_conversation_turn() {
    use crate::protocol::{CommandSource, OperationOutcome::*, SessionUsage};
    let cmd = json!({"name":"usage","description":"Show session token usage and account quota"});
    let entries = std::slice::from_ref(&cmd);
    assert_eq!(ServerBuild::V1_5_27.source("usage", entries, 2), CommandSource::Session);
    let commands_only = ServerBuild::parse("1.5.31").unwrap();
    assert!(!commands_only.supports_handoff());
    assert_eq!(commands_only.source("usage", entries, 3), ServerBuild::V1_5_32.source("usage", entries, 3));
    assert_eq!(ServerBuild::V1_5_32.source("usage", entries, 3),
        CommandSource::AntigravityUsage { revision: 3 });
    assert_eq!(ServerBuild::V1_5_32.source("usage", &[cmd.clone(), cmd], 4), CommandSource::Session);

    let mut session = test_session();
    session.opened(&mut Vec::new());
    let mut events = Vec::new();
    let report = "### Session\n- Context: 6 / 100 tokens (6%)\n- Total tokens: 120\n\n### Quota\n- Private";
    let expected = Usage(SessionUsage { context: Some((6, 100)), tokens: 120 });
    let loaded = "### Session\n- Total tokens: 0\n\n### Quota\n- Private";
    for (text, count, reason, outcome) in [
        (report, 1, "end_turn", expected),
        (loaded, 1, "end_turn", Usage(SessionUsage { context: None, tokens: 0 })),
        ("### Session\n- Context: 123", 1, "end_turn", Rejected),
        (report, 2, "end_turn", Rejected),
        (report, 1, "cancelled", Rejected),
    ] {
        session.usage_query = Some(usage::Query::new("query"));
        session.begin_prompt("/usage".into(), None, &mut events);
        for _ in 0..count {
            let chunk = serde_json::from_value(json!({
                "sessionUpdate":"agent_message_chunk", "content":{"type":"text", "text":text},
            })).unwrap();
            assert!(session.update(chunk, &mut events));
        }
        let result = prompt_result(Ok(json!({"stopReason":reason})), "s");
        session.finish_prompt(result, &mut events, |_| panic!("cannot inspect unrelated turns"));
        assert!(events.is_empty());
        let q = session.usage_query.as_ref().unwrap();
        assert_eq!(q.result("query"), Some(outcome));
        assert_eq!(q.result("old"), Some(Unknown));
    }
    session.begin_prompt("next".into(), None, &mut events);
    assert!(matches!(events.first(), Some(ConversationEvent::TurnStarted { .. })));
}

#[test]
fn network_failure_is_not_an_answer_even_when_acp_finishes_normally() {
    use crate::conversation::{MessageRole, TurnEndReason};
    use std::io::Write;
    let mut session = test_session();
    session.opened(&mut Vec::new());
    let text = "\n⚠ There was a network issue connecting to the server, please try again.\n";
    for quoted in [false, true] {
        let mut events = Vec::new();
        session.begin_prompt("test".into(), None, &mut events);
        let chunk = serde_json::from_value(json!({
            "sessionUpdate":"agent_message_chunk","messageId":"step-2",
            "content":{"type":"text","text":text}
        })).unwrap();
        assert!(session.update(chunk, &mut events));
        assert!(!events.iter().any(|e| matches!(e, ConversationEvent::MessageDelta { .. })));
        let mut file = tempfile::tempfile().unwrap();
        writeln!(file, "{}", json!({"step_index":1,"type":"ERROR_MESSAGE","source":"SYSTEM",
            "status":"DONE","error":"private diagnostic"})).unwrap();
        if quoted {
            writeln!(file, "{}", json!({"step_index":2,"type":"PLANNER_RESPONSE",
                "source":"MODEL","status":"DONE","content":text})).unwrap();
        }
        let result = prompt_result(Ok(json!({"stopReason":"end_turn"})), "s");
        session.finish_prompt(result, &mut events, |_| Some(file));
        let expected = if quoted { TurnEndReason::Completed } else { TurnEndReason::Failed };
        assert!(matches!(events.last(), Some(ConversationEvent::TurnEnded { reason, .. }) if *reason == expected));
        assert_eq!(events.iter().any(|e| matches!(e, ConversationEvent::MessageDone {
            role: MessageRole::Assistant, text: s, ..
        } if s == text)), quoted);
    }
}

#[test]
fn executor_failure_is_not_a_reply_but_a_verified_quote_still_is() {
    use crate::conversation::{MessageRole, TurnEndReason};
    use std::io::Write;
    let mut session = test_session();
    session.opened(&mut Vec::new());
    let prefix = "\n⚠ agent executor error: ";
    let quote = format!("{prefix}test message");
    for (step, native, expected) in [(1, 0, false), (3, 1, false), (5, 5, true),
        (0, 7, false), (0, 9, true), (0, 11, false)] {
        let mut events = Vec::new();
        session.begin_prompt("test".into(), None, &mut events);
        for text in [prefix, "test message"] {
            let mut value = json!({
                "sessionUpdate": "agent_message_chunk", "messageId": format!("step-{step}"),
                "content": {"type": "text", "text": text}
            });
            if step == 0 { value.as_object_mut().unwrap().remove("messageId"); }
            let chunk = serde_json::from_value(value).unwrap();
            assert!(session.update(chunk, &mut events));
        }
        assert!(!events.iter().any(|e| matches!(e, ConversationEvent::MessageDelta { .. })));
        let mut file = tempfile::tempfile().unwrap();
        if step == 0 {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
            let input = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","status":"DONE",
                "created_at":if native == 11 { now - 60_000 } else { now },
                "step_index":native-1,"content":if native == 7 { "other" } else { "test" }});
            writeln!(file, "{input}").unwrap();
        }
        let row = json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE",
            "step_index":native,"content":quote});
        writeln!(file, "{row}").unwrap();
        let result = prompt_result(Ok(json!({"stopReason":"end_turn"})), "s");
        session.finish_prompt(result, &mut events, |_| (native != 0).then_some(file));
        let reason = if expected { TurnEndReason::Completed } else { TurnEndReason::Failed };
        assert!(matches!(events.last(), Some(ConversationEvent::TurnEnded { reason: r, .. }) if *r == reason));
        let replies = events.iter().filter_map(|event| match event {
            ConversationEvent::MessageDone { role: MessageRole::Assistant, text, .. } => Some(text),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(replies, expected.then_some(&quote).into_iter().collect::<Vec<_>>());
        if !expected { assert!(!format!("{events:?}").contains("test message")); }
    }
}

#[test]
fn usage_projection_history_and_invalid_counts_do_not_leak_between_prompts() {
    let mut session = test_session();
    let mut events = Vec::new();
    let context = |used: u64, size: u64| {
        serde_json::from_value(json!({
            "sessionUpdate":"usage_update","used":used,"size":size
        }))
        .unwrap()
    };
    session.update(context(3, 10), &mut events);
    session.opened(&mut events);
    let response = || {
        prompt_result(
            Ok(json!({"stopReason":"end_turn",
        "usage":{"inputTokens":u64::MAX,"outputTokens":1}})),
            "s",
        )
    };
    for round in 0..3 {
        session.begin_prompt("test".into(), None, &mut events);
        if round == 1 {
            session.update(context(5, 10), &mut events);
            session.update(context(4, 10), &mut events);
        }
        session.update(context(0, 0), &mut events);
        session.update(context(11, 10), &mut events);
        session.finish_prompt(response(), &mut events, |_| panic!("ordinary prompt read the journal"));
    }
    let projected: Vec<_> = events
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                ConversationEvent::UsageUpdated { .. }
                    | ConversationEvent::ContextUsageUpdated { .. }
            )
        })
        .collect();
    assert_eq!(
        projected,
        [ConversationEvent::ContextUsageUpdated { used: 4, size: 10 }]
    );
    assert!(
        prompt_result(
            Ok(json!({"stopReason":"end_turn","sessionId":"stale",
        "usage":{"inputTokens":1,"outputTokens":2}})),
            "s"
        )
        .is_err()
    );
}

#[test]
fn restore_reads_acp_reply_before_ready() {
    let launch = AcpAgent::from_args(["node", "-e", PEER, "unused", "restore"]).unwrap();
    let mut adapter = AntigravityAdapter::new(launch, spec());
    adapter.resume("s".into()).unwrap();
    let facts = adapter.restore_facts().unwrap();
    assert!(facts.confirmed && facts.id=="s");
    assert_eq!(facts.model.as_deref(),Some("a"));
    assert_eq!(facts.effort.as_deref(),Some("high"));
    use crate::protocol::{PermissionFact,AgMode};
    assert_eq!(facts.permission,Some(PermissionFact::Antigravity(AgMode::Plan)));
    adapter.shutdown().unwrap();
}

#[test]
fn acp_permission_requires_both_updates_and_correlated_mode_reply() {
    use crate::protocol::{AgMode, OperationOutcome::Applied, PermissionFact::Antigravity};
    for case in [
        "early",
        "ok",
        "foreign",
        "missing",
        "model",
        "single",
        "revoke",
        "wrong-session",
        "approval",
        "conflict",
        "model-drift",
    ] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut a, meta) = connected(&format!("permission-{case}"), log.path());
        for (i, mode) in [AgMode::Default, AgMode::Plan].into_iter().enumerate() {
            let source = a.material_scope();
            let op = CheckedOperation::permission(
                meta.clone(),
                i.to_string(),
                source.clone(),
                Antigravity(mode),
            );
            assert!(
                a.execute_checked(&operation(meta.clone(), &source, "mode", "accept-edits"))
                    .is_err()
            );
            if case == "single" {
                assert!(a.execute_checked(&op).is_err());
                assert!(std::fs::read(log.path()).unwrap().is_empty());
                break;
            }
            let ack = a.execute_checked(&op).unwrap();
            a.poll(MAX_POLL_WAIT).unwrap();
            assert_ne!(
                a.model_result(&operation(meta.clone(), &source, "model", "a")),
                Some(Applied)
            );
            if !matches!(case, "early" | "ok") {
                assert_ne!(a.model_result(&op), Some(Applied), "{case}");
                assert!(a.permission_fact().is_none());
                assert!(a.send(next_turn()).is_err());
                break;
            }
            assert!(ack.accepted());
            assert_eq!(a.model_options().unwrap().current, "a");
            assert_eq!(a.model_result(&op), Some(Applied));
            assert!(a.execute_checked(&op).is_err());
            let wire = std::fs::read_to_string(log.path()).unwrap();
            assert_eq!(wire.lines().count(), i + 1);
            let frame: Value = serde_json::from_str(wire.lines().last().unwrap()).unwrap();
            assert_eq!(
                frame["params"],
                json!({"sessionId":"s","configId":"mode","value":if i==0 {"plan"} else {"default"}})
            );
        }
        a.shutdown().unwrap();
    }
}

#[test]
fn acp_permission_model_reply_cannot_authorize_mode_drift() {
    use crate::protocol::{AgMode, OperationOutcome::Applied, PermissionFact::Antigravity};
    for case in ["permission-drift", "permission-early"] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut a, meta) = connected(case, log.path());
        let initial = a.material_scope();
        let model = operation(meta.clone(), &initial, "model", "b");
        let permission = CheckedOperation::permission(
            meta.clone(),
            "op".into(),
            initial,
            Antigravity(AgMode::Default),
        );
        a.execute_checked(&model).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        while a.model_result(&model).is_none() {
            a.poll(MAX_POLL_WAIT).unwrap();
            assert!(Instant::now() < deadline);
        }
        assert_ne!(a.model_result(&permission), Some(Applied));
        assert!(a.execute_checked(&permission).is_err());
        if case == "permission-drift" {
            assert!(a.permission_fact().is_none());
            assert!(a.send(next_turn()).is_err());
        } else {
            assert_eq!(a.model_result(&model), Some(Applied));
            assert_eq!(a.permission_fact(), Some(Antigravity(AgMode::Default)));
        }
        a.shutdown().unwrap();
    }
}

#[test]
fn acp_permission_stale_observation_cannot_be_a_restore_baseline() {
    use crate::protocol::{AgMode, PermissionFact::Antigravity};
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut a, meta) = connected("permission-stale", log.path());
    assert!(a.restore_facts().unwrap().permission.is_none());
    assert!(a.send(next_turn()).is_err());
    let op = CheckedOperation::permission(
        meta,
        "op".into(),
        a.material_scope(),
        Antigravity(AgMode::Default),
    );
    assert!(a.execute_checked(&op).is_err());
    assert!(std::fs::read(log.path()).unwrap().is_empty());
    a.shutdown().unwrap();
}

#[test]
fn acp_permission_queued_prompt_is_not_a_delivery_receipt() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut a, _) = connected("permission-plan", log.path());
    let (tx, rx) = async_channel::bounded(1);
    let writer = std::mem::replace(&mut a.worker.as_mut().unwrap().commands, tx);
    let result = a.send(next_turn());
    let held = rx.try_recv().unwrap();
    a.worker.as_mut().unwrap().commands = writer;
    a.session
        .as_ref()
        .unwrap()
        .revoked
        .store(true, Ordering::Release);
    a.queue(held).unwrap();
    let _ = a.poll(MAX_POLL_WAIT);
    a.shutdown().unwrap();
    assert!(result.is_err());
    assert!(std::fs::read(log.path()).unwrap().is_empty());
}

#[test]
fn acp_permission_plan_only_model_must_preserve_confirmed_mode() {
    use crate::protocol::OperationOutcome::Applied;
    for case in [
        "permission-plan-only",
        "permission-plan-only-removed",
        "permission-plan-only-same",
    ] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut a, meta) = connected(case, log.path());
        assert!(a.permission_fact().is_none());
        let op = operation(meta, &a.material_scope(), "model", "b");
        a.execute_checked(&op).unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        while a.model_result(&op).is_none() {
            a.poll(MAX_POLL_WAIT).unwrap();
            assert!(Instant::now() < deadline);
        }
        if case.ends_with("-same") {
            assert_eq!(a.model_result(&op), Some(Applied));
            assert!(a.permission_fact().is_none());
        } else {
            assert_ne!(a.model_result(&op), Some(Applied), "{case}");
            assert!(a.send(next_turn()).is_err());
        }
        a.shutdown().unwrap();
    }
}

#[test]
fn acp_permission_mode_reply_cannot_regrant_invalid_model() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut a, meta) = connected("permission-no-model", log.path());
    assert!(a.model_options().is_none());
    let op = CheckedOperation::permission(
        meta,
        "p".into(),
        a.material_scope(),
        a.permission_fact().unwrap(),
    );
    assert!(a.execute_checked(&op).unwrap().accepted());
    assert!(a.model_options().is_none());
    a.shutdown().unwrap();
}

#[test]
fn acp_permission_keeps_commands_until_replacement() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut a, meta) = connected("permission-commands", log.path());
    assert_eq!(a.list_commands()[0].name, "help");
    assert!(a.model_options().is_some());
    for i in 0..2 {
        let op = CheckedOperation::permission(
            meta.clone(),
            i.to_string(),
            a.material_scope(),
            a.permission_fact().unwrap(),
        );
        assert!(a.execute_checked(&op).unwrap().accepted());
        if i == 0 {
            assert_eq!(a.list_commands().len(), 1);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    while !a.list_commands().is_empty() {
        a.poll(MAX_POLL_WAIT).unwrap();
        assert!(Instant::now() < deadline);
    }
    a.shutdown().unwrap();
}

#[test]
fn acp_permission_preserves_fresh_menu_and_rejects_previous_selection() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut a, meta) = connected("permission-ok", log.path());
    let model = operation(meta.clone(), &a.material_scope(), "model", "b");
    a.execute_checked(&model).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while a.model_result(&model).is_none() {
        a.poll(MAX_POLL_WAIT).unwrap();
        assert!(Instant::now() < deadline);
    }
    assert_eq!(
        a.model_result(&model),
        Some(crate::protocol::OperationOutcome::Applied)
    );
    let op = CheckedOperation::permission(
        meta,
        "p".into(),
        a.material_scope(),
        a.permission_fact().unwrap(),
    );
    assert!(a.execute_checked(&op).unwrap().accepted());
    assert_eq!(a.model_options().unwrap().current, "b");
    assert!(a.execute_checked(&model).is_err());
    a.shutdown().unwrap();
}
