use super::*;
use crate::conversation::composer::materials::{
    Context, Limits, MaterialDraft, Selection, Target, preview,
};
use crate::protocol::OperationOutcome::{Accepted, Unknown};
use base64::{Engine, engine::general_purpose::STANDARD};

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn image(meta: &EventMeta, text: &str) -> (CheckedOperation, impl FnOnce()) {
    let ctx = Context {
        target: Target {
            user: "u".into(),
            workspace: "workspace".into(),
            card: meta.card_id.clone(),
            session: meta.session_id.clone(),
            account: "fixture".into(),
            route: "fixture-route".into(),
            provider: meta.provider,
            label: "fixture".into(),
        },
        limits: Limits {
            mime: vec!["image/png".into()],
            bytes: 4096,
            count: 1,
            literal: true,
        },
        files: vec![],
    };
    let mut draft = MaterialDraft::default();
    let pick = Selection::Clipboard(STANDARD.decode(PNG).unwrap().into());
    draft.add(preview(&ctx, &pick, &[]).unwrap()).unwrap();
    let (write, revoke) = crate::owner::materials::fixture_write(
        meta,
        ctx,
        vec![],
        draft,
        vec![text.len() / 2],
        text.into(),
    );
    (
        CheckedOperation::materials(meta.clone(), "picture".into(), write),
        revoke,
    )
}

#[test]
fn image_picker_requires_an_explicit_provider_and_a_receipt_on_this_connection() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&root).unwrap();
    for (mode, config, host, called, images) in [
        ("choice-image-ok", "gemini", "http://127.0.0.1:3744", true, true),
        ("choice-image-denied", "gemini", "https://example.test", true, false),
        ("choice-image-alias", "gemini", "https://example.test", true, false),
        ("choice-image-ok", "", "https://example.test", false, false),
        ("choice-image-ok", "gemini", "http://example.test", false, false),
        ("choice-image-ok", "gemini", "https://example.test/?q=hidden", false, false),
    ] {
        let log = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(root.join("settings.json"), json!({"modelProvider":config}).to_string()).unwrap();
        let peer = AcpAgent::from_args(["node", "-e", PEER, log.path().to_str().unwrap(), mode])
            .unwrap().into_config()
            .env("HOME", home.path().to_str().unwrap())
            .env("GEMINI_API_KEY", "isolated-fixture")
            .env("GOOGLE_GEMINI_BASE_URL", host);
        let mut adapter = AntigravityAdapter::new(AcpAgent::new(peer), spec())
            .with_catalog(Some(root.clone()));
        adapter.start(spec()).unwrap();
        wait_for_catalog(&mut adapter, mode);
        let input = adapter.workspace_input().expect("ordinary paths remain available");
        assert_eq!(input.images, images, "{mode}: {host}");
        assert_eq!(input.label.contains("127.0.0.1:3744"), images);
        adapter.shutdown().unwrap();
        assert_eq!(std::fs::read_to_string(log.path()).unwrap(), if called { "method\n" } else { "" });
    }
}

#[test]
fn managed_gateway_antigravity_enables_images_and_terminal_detach_without_gemini_api_key() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("settings.json"), "{}").unwrap();
    let log = tempfile::NamedTempFile::new().unwrap();
    let peer = AcpAgent::from_args([
        "node",
        "-e",
        PEER,
        log.path().to_str().unwrap(),
        "choice-image-ok",
    ])
    .unwrap()
    .into_config()
    .env("HOME", home.path().to_str().unwrap())
    .env("MATOU_AGY_CARD_GATEWAY", "1")
    .env("AGY_LLM_GATEWAY_URL", "http://127.0.0.1:49999/genai")
    .env("AGY_LLM_GATEWAY_API_KEY", "managed-session-token")
    .env("AGY_LLM_GATEWAY_MODELS", "gemini-4-neon");
    let mut adapter = AntigravityAdapter::new(AcpAgent::new(peer), spec())
        .with_catalog(Some(root));
    adapter.start(spec()).unwrap();
    wait_for_catalog(&mut adapter, "choice-image-ok");
    let input = adapter
        .workspace_input()
        .expect("managed gateway workspace input available");
    assert!(
        input.images,
        "managed gateway Antigravity must grant image attachments"
    );
    assert!(
        adapter.preflight_detach().is_some(),
        "managed gateway Antigravity must pass terminal handoff preflight"
    );
    adapter.shutdown().unwrap();
}

#[test]
fn missing_capability_stale_identity_pending_permission_and_revoked_grants_write_nothing() {
    for mode in ["ok", "image-off", "image-pending", "image-on"] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut adapter, meta) = connected(mode, log.path());
        let (op, revoke) = image(&meta, "左边右边");
        if mode == "image-on" {
            revoke();
        }
        assert_eq!(
            adapter.execute_checked(&op).unwrap_err().code,
            "unsupported"
        );
        for field in ["generation", "session", "card"] {
            let mut stale = meta.clone();
            match field {
                "generation" => stale.generation += 1,
                "card" => stale.card_id.push('x'),
                _ => stale.session_id.push('x'),
            }
            assert!(adapter.execute_checked(&image(&stale, "").0).is_err());
        }
        adapter.shutdown().unwrap();
        assert!(
            !std::fs::read_to_string(log.path())
                .unwrap()
                .contains("session/prompt")
        );
    }
}

#[test]
fn one_native_request_keeps_anchor_and_correlates_only_its_own_result() {
    for mode in [
        "image-on",
        "image-hold",
        "image-other",
        "image-error",
        "image-disconnect",
    ] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut adapter, meta) = connected(mode, log.path());
        let (op, revoke) = image(&meta, "左边右边");
        let ack = adapter.execute_checked(&op).unwrap();
        assert_eq!(ack.op_id(), "picture");
        assert!(!ack.accepted());
        assert!(adapter.execute_checked(&op).is_err());
        // The peer appends the inbound frame before replying or disconnecting.
        // A later revocation cannot turn delivery uncertainty into a safe retry.
        let until = Instant::now() + Duration::from_secs(4);
        while log.as_file().metadata().unwrap().len() == 0 {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        revoke();
        if mode == "image-hold" {
            assert_eq!(adapter.material_result(&op), None);
            adapter.interrupt().unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        while adapter.material_result(&op).is_none() {
            let _ = adapter.poll(MAX_POLL_WAIT);
            assert!(Instant::now() < deadline);
        }
        let expected = if matches!(mode, "image-on" | "image-hold") {
            Accepted
        } else {
            Unknown
        };
        assert_eq!(adapter.material_result(&op), Some(expected));
        let other = CheckedOperation::for_test(
            "other",
            meta.clone(),
            "owner",
            CheckedAction::NativeMaterials,
        );
        assert_eq!(adapter.material_result(&other), None);
        assert!(adapter.execute_checked(&op).is_err());
        assert_eq!(adapter.material_result(&op), Some(expected));
        adapter.shutdown().unwrap();
        assert_eq!(adapter.material_result(&op), None);
        let wire = std::fs::read_to_string(log.path()).unwrap();
        let frames: Vec<Value> = wire
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(frames.len(), if mode == "image-hold" { 2 } else { 1 });
        assert_eq!(frames[0]["method"], "session/prompt");
        assert_eq!(
            frames[0]["params"],
            json!({"sessionId":"s","prompt":[
                {"type":"text","text":"左边"},{"type":"image","mimeType":"image/png","data":PNG},{"type":"text","text":"右边"}
            ]})
        );
    }
}

#[test]
fn reconnect_same_session_cannot_inherit_image_capability_or_old_operation() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("image-on", log.path());
    let (op, _grant) = image(&meta, "");
    adapter.shutdown().unwrap();
    adapter.launch = AcpAgent::from_args([
        "node",
        "-e",
        PEER,
        log.path().to_str().unwrap(),
        "image-off",
    ])
    .unwrap()
    .into_config();
    adapter.resume("s".into()).unwrap();
    assert!(!adapter.supports_materials());
    assert!(adapter.execute_checked(&op).is_err());
    adapter.shutdown().unwrap();
    assert_eq!(log.as_file().metadata().unwrap().len(), 0);
}

#[test]
fn image_only_has_no_synthetic_text_and_no_followup_command() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("image-on", log.path());
    let (slash, _) = image(&meta, "/compact");
    assert!(adapter.execute_checked(&slash).is_err());
    let (op, _) = image(&meta, "");
    adapter.execute_checked(&op).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut linked = 0;
    while adapter.material_result(&op).is_none() || linked == 0 {
        for event in adapter.poll(MAX_POLL_WAIT).unwrap() {
            let mut stale = event.clone();
            stale.meta.generation += 1;
            assert!(adapter.take_message_images(&stale).is_none());
            if let Some(images) = adapter.take_message_images(&event) {
                assert!(matches!(&event.event, ConversationEvent::MessageDone {
                    item_id, text, role: crate::conversation::MessageRole::User, ..
                } if *item_id == images.message && text == "[图片]"));
                assert_eq!(images.positions.len(), 1);
                assert_eq!(images.positions[0].1, 0);
                assert!(adapter.take_message_images(&event).is_none());
                linked += 1;
            }
        }
        assert!(Instant::now() < deadline);
    }
    assert_eq!(linked, 1);
    assert_eq!(adapter.material_result(&op), Some(Accepted));
    adapter.shutdown().unwrap();
    let one: Value = serde_json::from_str(&std::fs::read_to_string(log.path()).unwrap()).unwrap();
    assert_eq!(
        one["params"]["prompt"],
        json!([{"type":"image","mimeType":"image/png","data":PNG}])
    );
}

#[test]
fn writer_rejects_a_permission_request_not_yet_polled() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let launch = AcpAgent::from_args([
        "node",
        "-e",
        PEER,
        log.path().to_str().unwrap(),
        "image-pending",
    ])
    .unwrap();
    let mut adapter = AntigravityAdapter::new(launch, spec());
    adapter.start(spec()).unwrap();
    // Hold the actual approval before routing. The SDK writer has already seen it.
    let held = loop {
        let event = adapter
            .worker
            .as_ref()
            .unwrap()
            .receive(Duration::from_secs(4))
            .unwrap();
        if matches!(event, WireEvent::Request(..)) {
            break event;
        }
        adapter.route(event, &mut vec![]).unwrap();
    };
    let meta = adapter.session.as_ref().unwrap().meta.clone();
    let (op, _) = image(&meta, "");
    assert!(!adapter.execute_checked(&op).unwrap().accepted());
    let deadline = Instant::now() + Duration::from_secs(4);
    while adapter.material_result(&op).is_none() {
        adapter.poll(MAX_POLL_WAIT).unwrap();
        assert!(Instant::now() < deadline);
    }
    assert_eq!(
        adapter.material_result(&op),
        Some(crate::protocol::OperationOutcome::Rejected)
    );
    adapter.route(held, &mut vec![]).unwrap();
    adapter.shutdown().unwrap();
    assert!(
        !std::fs::read_to_string(log.path())
            .unwrap()
            .contains("session/prompt")
    );
}

#[test]
fn unrelated_reply_cannot_finish_delivery_or_cross_a_generation() {
    for retire in [false, true] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let (mut adapter, meta) = connected("image-out-of-order", log.path());
        let (op, _) = image(&meta, "");
        adapter.execute_checked(&op).unwrap();
        wait_finished(&mut adapter);
        assert_eq!(adapter.material_result(&op), None);
        if retire {
            adapter.set_generation(meta.generation + 1);
            assert!(!adapter.supports_materials());
            adapter.shutdown().unwrap();
            adapter.resume(meta.session_id.clone()).unwrap();
            assert!(adapter.supports_materials());
            assert_eq!(adapter.material_result(&op), None);
            assert!(adapter.execute_checked(&op).is_err());
        } else {
            adapter.interrupt().unwrap();
            assert_eq!(adapter.material_result(&op), Some(Accepted));
            assert!(
                adapter
                    .poll(Duration::ZERO)
                    .unwrap()
                    .iter()
                    .any(|event| matches!(
                        event.event,
                        ConversationEvent::TurnEnded {
                            reason: crate::conversation::TurnEndReason::Interrupted,
                            ..
                        }
                    ))
            );
        }
        adapter.shutdown().unwrap();
        assert_eq!(
            std::fs::read_to_string(log.path())
                .unwrap()
                .matches("session/prompt")
                .count(),
            1
        );
    }
}

#[test]
fn generation_change_before_publication_writes_nothing() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("image-on", log.path());
    let (op, _) = image(&meta, "");
    let (tx, rx) = async_channel::bounded(1);
    let original = std::mem::replace(&mut adapter.worker.as_mut().unwrap().commands, tx);
    adapter.execute_checked(&op).unwrap();
    adapter.worker.as_mut().unwrap().commands = original;
    adapter.set_generation(meta.generation + 1);
    let worker = adapter.worker.as_ref().unwrap();
    worker.commands.try_send(rx.try_recv().unwrap()).unwrap();
    assert!(matches!(
        worker.receive(Duration::from_secs(4)).unwrap(),
        WireEvent::MaterialNotSent
    ));
    adapter.shutdown().unwrap();
    assert_eq!(log.as_file().metadata().unwrap().len(), 0);
}

#[test]
fn refusal_is_delivery_but_not_a_successful_turn() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("image-refuse", log.path());
    let (op, _) = image(&meta, "");
    adapter.execute_checked(&op).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        for event in adapter.poll(MAX_POLL_WAIT).unwrap() {
            if let ConversationEvent::TurnEnded { reason, .. } = event.event {
                assert_eq!(reason, crate::conversation::TurnEndReason::Failed);
                assert_eq!(adapter.material_result(&op), Some(Accepted));
                return;
            }
        }
        assert!(Instant::now() < deadline);
    }
}

#[test]
fn revoke_while_queued_rejects_without_sending_and_unlocks_next_prompt() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let (mut adapter, meta) = connected("image-on", log.path());
    let (op, revoke) = image(&meta, "左边右边");
    let (tx, rx) = async_channel::bounded(1);
    let original = std::mem::replace(&mut adapter.worker.as_mut().unwrap().commands, tx);
    assert!(!adapter.execute_checked(&op).unwrap().accepted());
    let held = rx.try_recv().unwrap();
    adapter.worker.as_mut().unwrap().commands = original;
    revoke();
    adapter.queue(held).unwrap();

    let deadline = Instant::now() + Duration::from_secs(4);
    while adapter.session.as_ref().unwrap().prompt_pending {
        adapter.poll(MAX_POLL_WAIT).unwrap();
        assert!(Instant::now() < deadline);
    }
    let count = || std::fs::read_to_string(log.path()).unwrap().lines().count();
    assert_eq!(count(), 0, "revoked material reached the peer");
    assert_eq!(
        adapter.material_result(&op),
        Some(crate::protocol::OperationOutcome::Rejected)
    );
    assert!(adapter.send(next_turn()).unwrap().accepted);
    while adapter.session.as_ref().unwrap().prompt_pending {
        adapter.poll(MAX_POLL_WAIT).unwrap();
        assert!(Instant::now() < deadline);
    }
    adapter.shutdown().unwrap();
    assert_eq!(count(), 1);
    let frame: Value = serde_json::from_str(&std::fs::read_to_string(log.path()).unwrap()).unwrap();
    assert_eq!(
        frame["params"]["prompt"],
        json!([{"type":"text","text":"continue"}])
    );
}

#[test]
fn worker_material_receipt() {
    use crate::conversation::{ConversationWorker, WorkerCommand, WorkerEvent};
    for mode in [
        "image-on",
        "image-off",
        "image-disconnect",
        "image-error",
        "image-late-foreign",
        "image-approval",
        "image-out-of-order",
        "image-hold",
    ] {
        let log = tempfile::NamedTempFile::new().unwrap();
        let launch =
            AcpAgent::from_args(["node", "-e", PEER, log.path().to_str().unwrap(), mode]).unwrap();
        let adapter = AntigravityAdapter::new(launch, spec());
        let (worker, events) =
            ConversationWorker::spawn(spec().card_id, spec().provider, Box::new(adapter));
        worker.send_command(WorkerCommand::Start(spec())).unwrap();
        let meta = loop {
            if let WorkerEvent::Envelope(e) = events.recv_timeout(Duration::from_secs(4)).unwrap()
                && matches!(e.event, ConversationEvent::Ready)
            {
                break e.meta;
            }
        };
        let (op, _grant) = image(&meta, "");
        let rx = worker.operation(op).unwrap();
        if matches!(mode, "image-approval" | "image-out-of-order") {
            loop {
                let WorkerEvent::Envelope(e) = events.recv_timeout(Duration::from_secs(3)).unwrap()
                else {
                    continue;
                };
                match e.event {
                    ConversationEvent::TurnStarted { turn_id } if mode == "image-out-of-order" => {
                        assert!(rx.try_recv().is_err());
                        let stopped = worker
                            .interrupt_material("picture".into(), turn_id)
                            .unwrap();
                        assert_eq!(
                            stopped.recv_timeout(Duration::from_secs(3)).unwrap(),
                            Accepted
                        );
                        break;
                    }
                    ConversationEvent::ApprovalRequested { request_id, .. } => {
                        assert!(rx.try_recv().is_err());
                        worker
                            .send_command(WorkerCommand::AnswerApproval {
                                meta: e.meta,
                                request_id,
                                decision: ApprovalDecision::Allow {
                                    option_id: "yes".into(),
                                    updated_input: None,
                                },
                            })
                            .unwrap();
                        break;
                    }
                    _ => {}
                }
            }
        }
        let result = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let expected = match mode {
            "image-on" | "image-approval" | "image-out-of-order" => Accepted,
            "image-off" => crate::protocol::OperationOutcome::Rejected,
            _ => Unknown,
        };
        assert_eq!(result, expected, "{mode}");
        if mode == "image-late-foreign" {
            // The SDK finishes the callback, but the foreign session must
            // never settle the earlier Unknown as delivered.
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(3)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
            );
        }
        if mode == "image-out-of-order" {
            assert!(events.try_iter().any(|e| matches!(
                e,
                WorkerEvent::Envelope(crate::conversation::EventEnvelope {
                    event: ConversationEvent::TurnEnded {
                        reason: crate::conversation::TurnEndReason::Interrupted,
                        ..
                    },
                    ..
                })
            )));
        }
        worker.shutdown().unwrap();
        assert_eq!(
            std::fs::read_to_string(log.path())
                .unwrap()
                .matches("session/prompt")
                .count(),
            usize::from(mode != "image-off")
        );
    }
}
