#![cfg(feature = "conversation-fake")]

use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, ApprovalDecision, ConversationEvent, EventMeta, ProviderId, QuestionAnswer,
    RequestOutcome, SendInput, SendIntent, StartSpec, TurnEndReason,
    dsh::{DshAdapter, DshLaunch},
};
use serde_json::Value;

fn fixture(mode: Option<&str>) -> DshLaunch {
    let mut env = BTreeMap::new();
    if let Some(mode) = mode {
        env.insert("MATOU_DSH_FIXTURE_MODE".into(), mode.into());
    }
    DshLaunch::new(
        "node",
        vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/dsh/fake-dsh.cjs")
                .into(),
        ],
    )
    .with_environment(env)
    .with_provider_model("deepseek-official", "fixture-model")
}

fn spec() -> StartSpec {
    StartSpec {
        provider: ProviderId::Dsh,
        card_id: "dsh-card".into(),
        generation: 4,
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
    }
}

#[test]
fn starts_sdk_profile_initializes_and_emits_ready_with_complete_identity() {
    let mut adapter = DshAdapter::new(fixture(None), spec());
    let session_id = adapter.start(spec()).unwrap();
    assert!(!session_id.is_empty());
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert!(
        matches!(events.as_slice(), [event] if matches!(event.event, ConversationEvent::Ready))
    );
    let ready = &events[0].meta;
    assert_eq!(ready.provider, ProviderId::Dsh);
    assert_eq!(ready.card_id, "dsh-card");
    assert_eq!(ready.session_id, session_id);
    assert_eq!(ready.generation, 4);
    assert_eq!(
        adapter.initialization().unwrap()["serverInfo"]["name"],
        "fixture-dsh-sdk"
    );
    adapter.shutdown().unwrap();
}

#[test]
fn waits_for_initialize_longer_than_one_poll_slice() {
    // The SDK answers initialize after its boot; the adapter's read slice is
    // only 100 ms. An empty slice must not be reported as a request timeout.
    let mut adapter = DshAdapter::new(fixture(Some("delayed-initialize")), spec())
        .with_timeouts(Duration::from_secs(2), Duration::from_secs(2));
    let started = Instant::now();
    let session_id = adapter.start(spec()).unwrap();
    assert!(!session_id.is_empty());
    assert!(started.elapsed() < Duration::from_secs(2));
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert!(
        matches!(events.as_slice(), [event] if matches!(event.event, ConversationEvent::Ready))
    );
    adapter.shutdown().unwrap();
}

#[test]
fn rejects_initialization_without_server_identity_and_never_emits_ready() {
    let mut adapter = DshAdapter::new(fixture(Some("missing-server-info")), spec());
    let error = adapter.start(spec()).unwrap_err();
    assert_eq!(error.code, "invalid_initialization");
    assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
}

#[test]
fn empty_or_partial_output_returns_within_bounded_poll() {
    let mut adapter = DshAdapter::new(fixture(Some("partial")), spec())
        .with_timeouts(Duration::from_millis(300), Duration::from_millis(100));
    let started = Instant::now();
    let error = adapter.start(spec()).unwrap_err();
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(matches!(
        error.code.as_str(),
        "invalid_frame" | "process_exited" | "initialize_timeout"
    ));
}

#[test]
fn ready_adapter_accepts_a_new_prompt_without_using_real_dsh() {
    let mut adapter = DshAdapter::new(fixture(None), spec());
    let session_id = adapter.start(spec()).unwrap();
    let receipt = adapter
        .send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        })
        .unwrap();
    assert!(receipt.accepted);
    assert_eq!(
        receipt.destination,
        matou_native_runtime::conversation::SendDestination::NewTurn
    );
    assert_eq!(adapter.session_id(), Some(session_id.as_str()));
    adapter.shutdown().unwrap();
}

#[test]
fn projects_new_session_events_tools_background_tasks_and_query_completion() {
    let mut adapter = DshAdapter::new(fixture(Some("events")), spec());
    adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    adapter
        .send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        })
        .unwrap();
    let events = adapter.poll(Duration::from_millis(100)).unwrap();
    assert!(events.iter().any(|envelope| matches!(
        envelope.event,
        ConversationEvent::MessageDone { ref text, .. } if text == "user text"
    )));
    assert!(events.iter().any(|envelope| matches!(
        envelope.event,
        ConversationEvent::MessageDone {
            role: matou_native_runtime::conversation::MessageRole::Assistant,
            ..
        }
    )));
    assert!(events.iter().any(|envelope| matches!(
        envelope.event,
        ConversationEvent::ToolStarted { ref tool_id, .. } if tool_id == "call-1"
    )));
    assert!(events.iter().any(|envelope| matches!(
        envelope.event,
        ConversationEvent::ToolEnded { ref tool_id, .. } if tool_id == "call-1"
    )));
    assert!(events.iter().any(|envelope| matches!(
        envelope.event,
        ConversationEvent::BackgroundTaskStarted { ref task_id, .. } if task_id == "child-1"
    )));
    assert!(events.iter().any(|envelope| matches!(
        envelope.event,
        ConversationEvent::BackgroundTaskEnded { ref task_id, .. } if task_id == "child-1"
    )));
    adapter.query("/compact").unwrap();
    adapter.wait().unwrap();
    let query_events = adapter.poll(Duration::ZERO).unwrap();
    assert!(query_events.iter().any(|envelope| matches!(
        envelope.event,
        ConversationEvent::MessageDone { ref text, .. } if text == "command complete"
    )));
    adapter.shutdown().unwrap();
}

#[test]
fn assistant_settlements_emit_only_provider_reported_usage_once_per_notification() {
    let mut adapter = DshAdapter::new(fixture(Some("usage")), spec());
    adapter.start(spec()).unwrap();
    adapter
        .send(SendInput {
            text: "test".into(),
            attachments: vec![],
            intent: SendIntent::NewTurn,
        })
        .unwrap();
    let events = adapter.poll(Duration::from_millis(100)).unwrap();
    let samples: Vec<_> = events
        .iter()
        .filter_map(|entry| match entry.event {
            ConversationEvent::UsageUpdated {
                input_tokens,
                output_tokens,
            } => Some((input_tokens, output_tokens)),
            _ => None,
        })
        .collect();
    assert_eq!(samples, [(24074, 690), (20, 3)]);
    adapter.shutdown().unwrap();
}

#[test]
fn status_running_does_not_create_a_synthetic_turn_before_real_turn_events() {
    let mut adapter = DshAdapter::new(fixture(Some("status-before-turn")), spec());
    adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    adapter
        .send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        })
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut events = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let batch = adapter
            .poll(remaining.min(Duration::from_millis(25)))
            .unwrap();
        let completed = batch.iter().any(|envelope| {
            matches!(
                &envelope.event,
                ConversationEvent::TurnEnded { turn_id, reason: TurnEndReason::Completed, .. }
                    if turn_id == "1"
            )
        });
        events.extend(batch);
        if completed {
            break;
        }
    }
    let event_types = || {
        events
            .iter()
            .map(|envelope| {
                format!("{:?}", envelope.event)
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect::<Vec<_>>()
    };
    let started = events
        .iter()
        .filter_map(|envelope| match &envelope.event {
            ConversationEvent::TurnStarted { turn_id } => Some(turn_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        started,
        vec!["1"],
        "received event types: {:?}",
        event_types()
    );
    assert!(started.iter().all(|turn_id| !turn_id.starts_with("dsh-status-")));

    let ended = events
        .iter()
        .filter_map(|envelope| match &envelope.event {
            ConversationEvent::TurnEnded {
                turn_id, reason, ..
            } => Some((turn_id.as_str(), *reason)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        ended,
        vec![("1", TurnEndReason::Completed)],
        "received event types before the deadline: {:?}",
        event_types()
    );
    adapter.shutdown().unwrap();
}

#[test]
fn parses_direct_user_message_data_and_keeps_a_stable_item_id() {
    let mut adapter = DshAdapter::new(fixture(Some("direct-user-message")), spec());
    adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    adapter
        .send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        })
        .unwrap();
    let events = adapter.poll(Duration::from_millis(100)).unwrap();
    let user = events.iter().find_map(|envelope| match &envelope.event {
        ConversationEvent::MessageDone {
            role: matou_native_runtime::conversation::MessageRole::User,
            text,
            item_id,
            ..
        } => Some((text.clone(), item_id.clone())),
        _ => None,
    });
    let (text, item_id) = user.expect("direct user message");
    assert_eq!(text, "direct user text");
    assert_eq!(item_id, "direct-user-1");
    adapter.shutdown().unwrap();
}

#[test]
fn filters_dsh_internal_context_messages_by_source_kind() {
    let mut adapter = DshAdapter::new(fixture(Some("internal-user-message")), spec());
    adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    adapter
        .send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        })
        .unwrap();
    let events = adapter.poll(Duration::from_millis(100)).unwrap();
    let messages = events
        .iter()
        .filter_map(|envelope| match &envelope.event {
            ConversationEvent::MessageDone { role, text, .. } => Some((*role, text.as_str())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        messages
            .iter()
            .filter(|(role, _)| *role == matou_native_runtime::conversation::MessageRole::User)
            .copied()
            .collect::<Vec<_>>(),
        vec![(
            matou_native_runtime::conversation::MessageRole::User,
            "真实用户消息"
        )]
    );
    assert_eq!(
        messages
            .iter()
            .filter(|(role, _)| *role == matou_native_runtime::conversation::MessageRole::System)
            .count(),
        2
    );
    adapter.shutdown().unwrap();
}

#[test]
fn reports_turn_error_before_failed_turn_end() {
    let mut adapter = DshAdapter::new(fixture(Some("turn-error")), spec());
    adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    adapter
        .send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        })
        .unwrap();

    let events = adapter.poll(Duration::from_millis(100)).unwrap();
    let error_index = events
        .iter()
        .position(|envelope| {
            matches!(
                &envelope.event,
                ConversationEvent::Error {
                    code,
                    message,
                    retryable: false,
                } if code == "MISSING_CREDENTIAL" && message.contains("no API key")
            )
        })
        .expect("turn error");
    let ended_index = events
        .iter()
        .position(|envelope| {
            matches!(
                &envelope.event,
                ConversationEvent::TurnEnded {
                    turn_id,
                    reason: TurnEndReason::Failed,
                    ..
                } if turn_id == "1"
            )
        })
        .expect("failed turn end");
    assert!(error_index < ended_index);
    adapter.shutdown().unwrap();
}

#[test]
fn resume_uses_the_same_id_and_drops_events_for_another_session() {
    let mut adapter = DshAdapter::new(fixture(Some("resume-events")), spec());
    let session_id = adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    adapter.resume(session_id.clone()).unwrap();
    let facts = adapter.restore_facts().unwrap();
    assert_eq!(facts.id, session_id);
    assert!(!facts.confirmed && facts.permission.is_none());
    assert_eq!(facts.model.as_deref(),Some("fixture-model"));
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert!(
        events
            .iter()
            .all(|envelope| envelope.meta.session_id == session_id)
    );
    assert!(
        events
            .iter()
            .any(|envelope| matches!(envelope.event, ConversationEvent::Ready))
    );
    assert!(adapter.take_diagnostics().iter().any(|frame| matches!(
        frame,
        matou_native_runtime::conversation::dsh::DshInbound::Notification { method, .. }
            if method == "session.event"
    )));
    adapter.shutdown().unwrap();
}

#[test]
fn takes_over_approval_and_questions_with_original_rpc_ids() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("frames.jsonl");
    let mut launch = fixture(Some("interactions"));
    launch
        .env
        .insert("MATOU_DSH_FIXTURE_LOG".into(), log.clone().into_os_string());
    let mut adapter = DshAdapter::new(launch, spec());
    adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    adapter
        .send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        })
        .unwrap();
    let requests = adapter.poll(Duration::from_millis(100)).unwrap();
    let approval = requests
        .iter()
        .find_map(|envelope| match &envelope.event {
            ConversationEvent::ApprovalRequested { .. } => Some(envelope.meta.clone()),
            _ => None,
        })
        .unwrap();
    let question = requests
        .iter()
        .find_map(|envelope| match &envelope.event {
            ConversationEvent::QuestionRequested { request_id, .. }
                if request_id == "question-1" =>
            {
                Some(envelope.meta.clone())
            }
            _ => None,
        })
        .unwrap();

    let error = adapter
        .answer_approval(
            &approval,
            "approval-1",
            ApprovalDecision::Allow {
                option_id: "allow-once".into(),
                updated_input: None,
            },
        )
        .unwrap_err();
    assert_eq!(error.code, "delivery_unknown");
    let error = adapter
        .answer_question(
            &question,
            "question-1",
            vec![
                QuestionAnswer {
                    question_id: "q1".into(),
                    selected_option_ids: vec!["yes".into()],
                    free_text: None,
                },
                QuestionAnswer {
                    question_id: "q2".into(),
                    selected_option_ids: vec![],
                    free_text: Some("custom".into()),
                },
            ],
        )
        .unwrap_err();
    assert_eq!(error.code, "delivery_unknown");
    let written = wait_for_log(
        &log,
        &[
            "\"id\":\"approval-1\"",
            "\"id\":\"question-1\"",
            "\"answers\"",
        ],
    );
    assert!(written.contains(r#""id":"approval-1""#));
    assert!(written.contains(r#""id":"question-1""#));
    assert!(written.contains(r#""outcome":"allowed-once""#));
    assert!(written.contains(
        r#""answers":[{"id":"q1","selected":["Yes"]},{"id":"q2","selected":[],"custom":"custom"}]"#
    ));
    adapter.shutdown().unwrap();
}

fn wait_for_log(path: &std::path::Path, needles: &[&str]) -> String {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let content = std::fs::read_to_string(path).unwrap_or_default();
        if needles.iter().all(|needle| content.contains(needle)) || Instant::now() >= deadline {
            return content;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn question_cancellation_invalidates_the_card_and_rejects_late_answers() {
    let mut adapter = DshAdapter::new(fixture(Some("question-cancel")), spec());
    adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    adapter
        .send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        })
        .unwrap();
    let events = adapter.poll(Duration::from_millis(100)).unwrap();
    let meta = events
        .iter()
        .find_map(|envelope| match envelope.event {
            ConversationEvent::QuestionRequested { .. } => Some(envelope.meta.clone()),
            _ => None,
        })
        .unwrap();
    assert!(events.iter().any(|envelope| matches!(
        envelope.event,
        ConversationEvent::RequestResolved {
            outcome: RequestOutcome::Cancelled,
            ..
        }
    )));
    let error = adapter
        .answer_question(&meta, "question-1", Vec::new())
        .unwrap_err();
    assert_eq!(error.code, "request_not_pending");
    adapter.shutdown().unwrap();
}

#[test]
fn only_supported_queries_are_sent_and_active_input_is_explicitly_unsupported() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("frames.jsonl");
    let mut launch = fixture(None);
    launch
        .env
        .insert("MATOU_DSH_FIXTURE_LOG".into(), log.clone().into_os_string());
    let mut adapter = DshAdapter::new(launch, spec());
    adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    let before = wait_for_log(&log, &["initialize"]);
    assert_eq!(
        adapter
            .list_commands()
            .iter()
            .map(|command| command.name.as_str())
            .collect::<Vec<_>>(),
        vec!["/compact", "/permission", "/plan", "/goal"]
    );
    assert_eq!(adapter.query("/unknown").unwrap_err().code, "unsupported");
    assert_eq!(
        adapter
            .send(SendInput {
                text: "steer".into(),
                attachments: Vec::new(),
                intent: SendIntent::SteerCurrent
            })
            .unwrap_err()
            .code,
        "unsupported"
    );
    assert_eq!(
        adapter
            .send(SendInput {
                text: "queue".into(),
                attachments: Vec::new(),
                intent: SendIntent::QueueNext
            })
            .unwrap_err()
            .code,
        "unsupported"
    );
    assert_eq!(wait_for_log(&log, &["initialize"]), before);
    adapter.query("/compact").unwrap();
    adapter.shutdown().unwrap();
}

#[test]
fn stop_closes_the_sdk_process_and_three_resumes_keep_the_original_id() {
    let mut adapter = DshAdapter::new(fixture(None), spec());
    let session_id = adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    adapter.interrupt().unwrap();
    assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
    for expected_generation in 5..=7 {
        assert_eq!(adapter.resume(session_id.clone()).unwrap(), session_id);
        let events = adapter.poll(Duration::ZERO).unwrap();
        assert!(
            events
                .iter()
                .any(|event| matches!(event.event, ConversationEvent::Ready)
                    && event.meta.generation == expected_generation)
        );
        adapter
            .send(SendInput {
                text: format!("resume input {expected_generation}"),
                attachments: Vec::new(),
                intent: SendIntent::NewTurn,
            })
            .unwrap();
        adapter.interrupt().unwrap();
    }
    adapter.shutdown().unwrap();
}

#[test]
fn resume_rejection_is_reported_without_creating_a_replacement_session() {
    let mut adapter = DshAdapter::new(fixture(Some("resume-rejected")), spec());
    let session_id = adapter.start(spec()).unwrap();
    adapter.poll(Duration::ZERO).unwrap();
    let error = adapter.resume(session_id).unwrap_err();
    assert_eq!(error.code, "rpc_rejected");
    assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
}

#[allow(dead_code)]
fn _meta_is_public_for_later_tasks(meta: &EventMeta) -> &str {
    &meta.session_id
}

#[allow(dead_code)]
fn _value_is_importable(value: &Value) -> bool {
    value.is_object()
}
