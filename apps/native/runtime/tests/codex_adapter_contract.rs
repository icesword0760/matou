use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, ApprovalDecision, CommandDescriptor, ControllerError, ConversationEvent,
    ConversationWorker, EngineState, EventEnvelope, EventMeta, MessageRole, ProviderId, Question,
    QuestionAnswer, RequestOutcome, SendDestination, SendInput, SendIntent, SendReceipt, StartSpec,
    Timeline, TimelineKind, ToolStatus, TurnEndReason, WorkerCommand, WorkerEvent,
    codex::{CodexAdapter, CodexLaunch, protocol::CodexInbound},
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_millis(60);
const STARTUP: Duration = Duration::from_millis(750);

struct Fixture {
    dir: PathBuf,
    spec: StartSpec,
    launch: CodexLaunch,
}

impl Fixture {
    fn new(scenario: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "matou-codex-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|path| path.join(if cfg!(windows) { "node.exe" } else { "node" }))
            .find(|path| path.is_absolute() && path.is_file())
            .expect("node on PATH for the offline fixture");
        let launch = CodexLaunch {
            executable: node,
            args: vec![OsString::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/codex/fake-codex.cjs",
            ))],
            env: BTreeMap::from([
                ("MATOU_CODEX_SCENARIO".into(), scenario.into()),
                (
                    "MATOU_CODEX_LOG".into(),
                    dir.join("wire.jsonl").into_os_string(),
                ),
            ]),
            inherit_env: false,
        };
        Self {
            spec: StartSpec {
                provider: ProviderId::Codex,
                card_id: dir.file_name().unwrap().to_string_lossy().into_owned(),
                generation: 4,
                cwd: dir.clone(),
            },
            dir,
            launch,
        }
    }

    fn adapter(&self) -> CodexAdapter {
        CodexAdapter::new(self.launch.clone(), self.spec.clone()).with_timeouts(STARTUP, STARTUP)
    }

    fn log(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("wire.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn opens_a_thread_only_after_initialize_and_ready_uses_thread_id() {
    let fixture = Fixture::new("normal");
    let mut adapter = fixture.adapter();
    adapter.set_model("fake-model").unwrap();
    adapter.set_permission_mode("on-request").unwrap();
    assert_eq!(adapter.start(fixture.spec.clone()).unwrap(), "thread-1");
    let events = adapter.poll(WAIT).unwrap();
    assert_eq!(events.len(), 1);
    let ready = &events[0];
    assert_eq!(ready.event, ConversationEvent::Ready);
    assert_eq!(ready.meta.provider, ProviderId::Codex);
    assert_eq!(ready.meta.card_id, fixture.spec.card_id);
    assert_eq!(ready.meta.session_id, "thread-1");
    assert_eq!(ready.meta.generation, 4);
    assert_eq!(
        adapter.initialization().unwrap()["userAgent"],
        "fake-codex/0.169.1"
    );
    let frames = fixture.log();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["method"], "initialize");
    assert_eq!(frames[0]["params"]["capabilities"]["experimentalApi"], true);
    assert_eq!(frames[1], json!({"method":"initialized"}));
    assert_eq!(frames[2]["method"], "thread/start");
    assert_eq!(
        frames[2]["params"],
        json!({
            "cwd": fixture.dir, "model":"fake-model", "approvalPolicy":"on-request",
        })
    );
    adapter.shutdown().unwrap();
}

#[test]
fn resumes_exact_thread_and_rejects_incorrect_readback() {
    let fixture = Fixture::new("normal");
    let mut adapter = fixture.adapter();
    assert_eq!(adapter.resume("old-thread".into()).unwrap(), "old-thread");
    assert_eq!(adapter.poll(WAIT).unwrap()[0].meta.session_id, "old-thread");
    let frames = fixture.log();
    assert_eq!(frames[2]["method"], "thread/resume");
    assert_eq!(frames[2]["params"]["threadId"], "old-thread");
    adapter.shutdown().unwrap();

    let fixture = Fixture::new("wrong-thread");
    let mut adapter = fixture.adapter();
    assert_eq!(
        adapter.resume("old-thread".into()).unwrap_err().code,
        "wrong_thread"
    );
    assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
}

#[test]
fn startup_failure_never_publishes_ready() {
    for (scenario, error, frame_count) in [
        ("init-stall", "initialize_timeout", 1),
        ("partial-init", "initialize_timeout", 1),
        ("thread-stall", "thread_timeout", 3),
        ("no-thread-id", "invalid_thread", 3),
        ("exit", "process_exited", 1),
    ] {
        let fixture = Fixture::new(scenario);
        let mut adapter = fixture.adapter();
        assert_eq!(
            adapter.start(fixture.spec.clone()).unwrap_err().code,
            error,
            "{scenario}"
        );
        assert!(
            adapter.poll(Duration::ZERO).unwrap().is_empty(),
            "{scenario}"
        );
        assert_eq!(fixture.log().len(), frame_count, "{scenario}");
    }
}

#[test]
fn poll_is_bounded_for_silent_and_partial_pipes() {
    for scenario in ["normal", "partial-live"] {
        let fixture = Fixture::new(scenario);
        let mut adapter = fixture.adapter();
        adapter.start(fixture.spec.clone()).unwrap();
        adapter.poll(Duration::ZERO).unwrap();
        let start = Instant::now();
        assert!(adapter.poll(Duration::from_secs(3)).unwrap().is_empty());
        assert!(
            start.elapsed() < Duration::from_millis(180),
            "{scenario}: {:?}",
            start.elapsed()
        );
        adapter.shutdown().unwrap();
    }
}

#[test]
fn live_bad_empty_and_truncated_frames_report_explicit_errors() {
    for scenario in ["bad-frame", "empty-frame", "partial-eof"] {
        let fixture = Fixture::new(scenario);
        let mut adapter = fixture.adapter();
        adapter.start(fixture.spec.clone()).unwrap();
        assert_eq!(
            adapter.poll(WAIT).unwrap()[0].event,
            ConversationEvent::Ready
        );
        assert_eq!(
            adapter.poll(STARTUP).unwrap_err().code,
            "invalid_frame",
            "{scenario}"
        );
    }
}

fn read_until(
    adapter: &mut CodexAdapter,
    done: impl Fn(&ConversationEvent) -> bool,
) -> Vec<EventEnvelope> {
    let deadline = Instant::now() + STARTUP;
    let mut events = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "event not received: {events:?}");
        events.extend(adapter.poll(remaining).unwrap());
        if events.iter().any(|frame| done(&frame.event)) {
            return events;
        }
    }
}

#[test]
fn projects_codex_lifecycle_into_the_existing_timeline() {
    let fixture = Fixture::new("lifecycle");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    let events = read_until(&mut adapter, |e| {
        matches!(e, ConversationEvent::BackgroundTaskEnded { .. })
    });

    for (index, frame) in events.iter().enumerate() {
        assert_eq!(frame.meta.sequence, index as u64 + 1);
        assert_eq!(frame.meta.provider, ProviderId::Codex);
        assert_eq!(frame.meta.card_id, fixture.spec.card_id);
        assert_eq!(frame.meta.session_id, "thread-1");
        assert_eq!(frame.meta.generation, 4);
    }
    let mut timeline = Timeline::default();
    let mut deltas = Vec::new();
    let mut lifecycle = Vec::new();
    for frame in &events {
        match &frame.event {
            ConversationEvent::MessageDelta { item_id, text, .. } => {
                assert_eq!(item_id, "message-1");
                deltas.push(text.as_str());
            }
            ConversationEvent::BackgroundTaskStarted { task_id, .. } => {
                assert_eq!(task_id, "agent:child-1");
                lifecycle.push("background-start");
            }
            ConversationEvent::TurnEnded {
                turn_id, reason, ..
            } => {
                assert_eq!(turn_id, "turn-1");
                assert_eq!(*reason, TurnEndReason::Completed);
                lifecycle.push("turn-end");
            }
            ConversationEvent::BackgroundTaskEnded { task_id, .. } => {
                assert_eq!(task_id, "agent:child-1");
                lifecycle.push("background-end");
            }
            _ => {}
        }
        timeline.apply(frame.clone());
    }
    assert_eq!(deltas, ["hello", " world"]);
    assert_eq!(
        lifecycle,
        ["background-start", "turn-end", "background-end"]
    );
    assert!(timeline.items().iter().any(|item| matches!(
        &item.kind, TimelineKind::AssistantText { text, streaming: false } if text == "hello world"
    )));
    let tools: Vec<_> = timeline
        .items()
        .iter()
        .filter_map(|item| match &item.kind {
            TimelineKind::Tool {
                name,
                status: Some(status),
                detail,
                ..
            } => {
                if name == "commandExecution" {
                    assert_eq!(detail.stream, "fixture output");
                    assert_eq!(detail.output.as_ref().unwrap()["exitCode"], 0);
                }
                Some((name.as_str(), *status))
            }
            _ => None,
        })
        .collect();
    for expected in [
        ("commandExecution", ToolStatus::Succeeded),
        ("fileChange", ToolStatus::Cancelled),
        ("lookup", ToolStatus::Failed),
        ("reasoning", ToolStatus::Succeeded),
    ] {
        assert!(tools.contains(&expected), "{tools:?}");
    }
    let ordinary_system_note = EventEnvelope {
        meta: EventMeta {
            sequence: 999,
            ..events[0].meta.clone()
        },
        event: ConversationEvent::MessageDone {
            role: MessageRole::System,
            turn_id: "turn-1".into(),
            item_id: "system-1".into(),
            text: "ordinary note".into(),
        },
    };
    timeline.apply(ordinary_system_note);
    assert_eq!(
        timeline
            .items()
            .iter()
            .filter(|item| item.kind == TimelineKind::CompactionBoundary)
            .count(),
        1
    );
    let unknown = adapter.take_unmapped_frames();
    assert!(unknown.contains(&CodexInbound::Notification {
        method: "future/item".into(),
        params: json!({"threadId":"thread-1","value":[1,2]}),
    }));
    assert!(unknown.iter().any(|frame| matches!(
        frame, CodexInbound::Notification { method, .. } if method == "process/exited"
    )));
}

fn approvals(events: &[EventEnvelope]) -> BTreeMap<&str, (&EventMeta, &str)> {
    events
        .iter()
        .filter_map(|frame| match &frame.event {
            ConversationEvent::ApprovalRequested {
                tool, request_id, ..
            } => Some((tool.as_str(), (&frame.meta, request_id.as_str()))),
            _ => None,
        })
        .collect()
}

fn approve(option: &str) -> ApprovalDecision {
    ApprovalDecision::Allow {
        option_id: option.into(),
        updated_input: None,
    }
}

#[test]
fn approves_three_native_request_shapes_once_and_waits_for_evidence() {
    let fixture = Fixture::new("approvals");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    let events = read_until(&mut adapter, |e| {
        matches!(
            e, ConversationEvent::ApprovalRequested { tool, .. } if tool == "permissions"
        )
    });
    let cards = approvals(&events);
    assert_eq!(cards.len(), 3);
    assert_eq!(
        events
            .iter()
            .filter(|frame| matches!(frame.event, ConversationEvent::ApprovalRequested { .. }))
            .count(),
        3
    );
    let (command_meta, command) = cards["commandExecution"];
    let (patch_meta, patch) = cards["fileChange"];
    let (permissions_meta, permissions) = cards["permissions"];
    assert_ne!(command, patch);
    assert_eq!(command_meta.session_id, "thread-1");
    assert_eq!(command_meta.generation, 4);
    assert_eq!(
        adapter
            .answer_approval(command_meta, command, approve("postpone"))
            .unwrap_err()
            .code,
        "unsupported"
    );
    let forged_meta = EventMeta {
        sequence: command_meta.sequence + 1,
        ..command_meta.clone()
    };
    assert_eq!(
        adapter
            .answer_approval(&forged_meta, command, approve("accept"))
            .unwrap_err()
            .code,
        "wrong_request_identity"
    );
    assert_eq!(
        adapter
            .answer_approval(command_meta, command, approve("acceptForSession"))
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    assert_eq!(
        adapter
            .answer_approval(command_meta, command, approve("accept"))
            .unwrap_err()
            .code,
        "request_not_pending"
    );
    assert!(
        adapter
            .poll(Duration::ZERO)
            .unwrap()
            .iter()
            .all(|frame| !matches!(frame.event, ConversationEvent::RequestResolved { .. }))
    );
    assert_eq!(
        adapter
            .answer_approval(patch_meta, patch, ApprovalDecision::Cancel)
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    assert_eq!(
        adapter
            .answer_approval(
                permissions_meta,
                permissions,
                ApprovalDecision::Deny {
                    option_id: None,
                    message: None
                }
            )
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    let events = read_until(&mut adapter, |e| {
        matches!(
            e, ConversationEvent::TurnStarted { turn_id } if turn_id == "next"
        )
    });
    for (id, expected) in [
        (command, RequestOutcome::Answered),
        (patch, RequestOutcome::Cancelled),
        (permissions, RequestOutcome::Answered),
    ] {
        let outcomes: Vec<_> = events
            .iter()
            .filter_map(|frame| match &frame.event {
                ConversationEvent::RequestResolved {
                    request_id,
                    outcome,
                } if request_id == id => Some(*outcome),
                _ => None,
            })
            .collect();
        assert_eq!(outcomes, [expected]);
    }
    assert_eq!(
        adapter
            .answer_approval(command_meta, command, approve("accept"))
            .unwrap_err()
            .code,
        "request_not_pending"
    );
    assert_eq!(
        &fixture.log()[3..],
        &[
            json!({"id":41,"result":{"decision":"acceptForSession"}}),
            json!({"id":"41","result":{"decision":"cancel"}}),
            json!({"id":-9,"result":{"permissions":{},"scope":"turn"}}),
            json!({"id":88,"error":{"code":-32000,"message":"Codex request is no longer active"}}),
        ]
    );
}

#[test]
fn grants_only_the_requested_permissions_and_reports_a_closed_pipe() {
    let fixture = Fixture::new("permission-grant");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    let events = read_until(&mut adapter, |e| {
        matches!(e, ConversationEvent::ApprovalRequested { .. })
    });
    let (meta, request) = approvals(&events)["permissions"];
    assert_eq!(
        adapter
            .answer_approval(meta, request, approve("accept"))
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    read_until(&mut adapter, |e| {
        matches!(
            e,
            ConversationEvent::RequestResolved {
                outcome: RequestOutcome::Answered,
                ..
            }
        )
    });
    assert_eq!(
        fixture.log()[3],
        json!({"id":-9,"result":{"permissions":{"network":{"enabled":true}},"scope":"turn"}})
    );

    let fixture = Fixture::new("broken-stdin");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    let events = read_until(&mut adapter, |e| {
        matches!(e, ConversationEvent::ApprovalRequested { .. })
    });
    let (meta, request) = approvals(&events)["commandExecution"];
    assert_eq!(
        adapter
            .answer_approval(meta, request, approve("accept"))
            .unwrap_err()
            .code,
        "pipe_write_failed"
    );
    assert_eq!(
        adapter
            .answer_approval(meta, request, approve("accept"))
            .unwrap_err()
            .code,
        "request_not_pending"
    );
    assert_eq!(fixture.log().len(), 3);
}

fn worker_until(
    events: &std::sync::mpsc::Receiver<WorkerEvent>,
    done: impl Fn(&WorkerEvent) -> bool,
) -> Vec<WorkerEvent> {
    let deadline = Instant::now() + STARTUP;
    let mut seen = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let event = events
            .recv_timeout(remaining)
            .unwrap_or_else(|error| panic!("{error}: {seen:?}"));
        let finished = done(&event);
        seen.push(event);
        if finished {
            return seen;
        }
    }
}

#[test]
fn worker_keeps_an_invalid_approval_editable_and_cancels_only_on_confirmation() {
    let fixture = Fixture::new("worker-approval");
    let (worker, events) = ConversationWorker::spawn(
        fixture.spec.card_id.clone(),
        ProviderId::Codex,
        Box::new(fixture.adapter()),
    );
    worker
        .send_command(WorkerCommand::Start(fixture.spec.clone()))
        .unwrap();
    let startup = worker_until(&events, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::ApprovalRequested { .. },
                ..
            })
        )
    });
    let WorkerEvent::Envelope(frame) = startup.last().unwrap() else {
        panic!()
    };
    let cards = approvals(std::slice::from_ref(frame));
    let (meta, id) = cards["commandExecution"];
    let answer = |decision| WorkerCommand::AnswerApproval {
        meta: meta.clone(),
        request_id: id.into(),
        decision,
    };
    worker
        .send_command(answer(approve("no-such-option")))
        .unwrap();
    let invalid = worker_until(
        &events,
        |event| matches!(event, WorkerEvent::Error(ControllerError::Adapter(error)) if error.code == "invalid_answer"),
    );
    assert!(invalid.iter().all(|event| !matches!(
        event,
        WorkerEvent::Envelope(EventEnvelope {
            event: ConversationEvent::RequestResolved { .. },
            ..
        })
    )));
    worker
        .send_command(answer(ApprovalDecision::Cancel))
        .unwrap();
    let resolutions = worker_until(&events, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::RequestResolved {
                    outcome: RequestOutcome::Cancelled,
                    ..
                },
                ..
            })
        )
    });
    assert!(
        !resolutions
            .iter()
            .any(|event| matches!(event, WorkerEvent::Error(_)))
    );
    assert!(resolutions.iter().any(|event| matches!(
        event,
        WorkerEvent::Envelope(EventEnvelope {
            event: ConversationEvent::RequestResolved {
                outcome: RequestOutcome::DeliveryUnknown,
                ..
            },
            ..
        })
    )));
    worker.shutdown().unwrap();
    assert_eq!(
        &fixture.log()[3..],
        &[json!({"id":41,"result":{"decision":"cancel"}})]
    );
}

fn question_cards(events: &[EventEnvelope]) -> Vec<(&EventMeta, &str, &[Question])> {
    events
        .iter()
        .filter_map(|frame| match &frame.event {
            ConversationEvent::QuestionRequested {
                request_id,
                questions,
                ..
            } => Some((&frame.meta, request_id.as_str(), questions.as_slice())),
            _ => None,
        })
        .collect()
}

fn answer(id: &str, choices: &[&str], text: Option<&str>) -> QuestionAnswer {
    QuestionAnswer {
        question_id: id.into(),
        selected_option_ids: choices.iter().map(|choice| (*choice).into()).collect(),
        free_text: text.map(str::to_owned),
    }
}

#[test]
fn routes_native_questions_and_typed_forms_without_swallowing_an_unsupported_request() {
    let fixture = Fixture::new("questions");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    let events = read_until(&mut adapter, |e| {
        matches!(
            e, ConversationEvent::MessageDone { item_id, .. } if item_id == "plain-1"
        )
    });
    assert_eq!(approvals(&events).len(), 1);
    let cards = question_cards(&events);
    assert_eq!(cards.len(), 3);
    let cancellations: Vec<_> = events.iter().filter_map(|frame| match &frame.event {
        ConversationEvent::QuestionRequested { cancel_supported, .. } => Some(*cancel_supported),
        _ => None,
    }).collect();
    assert_eq!(cancellations, [false, true, true]);
    assert!(events.iter().any(|frame| matches!(&frame.event,
        ConversationEvent::Error { code, .. } if code == "unsupported"
    )));
    let (native_meta, native, native_questions) = cards[0];
    assert_eq!(native_questions.len(), 3);
    assert!(!native_questions[0].multiple && !native_questions[0].allow_free_text);
    assert!(native_questions[1].allow_free_text && native_questions[2].allow_free_text);
    let (form_meta, form, form_questions) = cards[1];
    let regions = form_questions.iter().find(|q| q.id == "regions").unwrap();
    assert!(regions.multiple && regions.required);
    assert!(
        !form_questions
            .iter()
            .find(|q| q.id == "comment")
            .unwrap()
            .required
    );
    let transport = form_questions.iter().find(|q| q.id == "transport").unwrap();
    assert_eq!(transport.options[0].id, "ship");
    assert_eq!(transport.options[0].label, "By sea");

    let (cancel_meta, cancel, _) = cards[2];
    assert_eq!(
        adapter
            .cancel_question(native_meta, native)
            .unwrap_err()
            .code,
        "unsupported"
    );
    assert_eq!(
        adapter
            .answer_question(
                native_meta,
                native,
                vec![
                    answer("color", &["Blue", "Red"], None),
                    answer("notes", &[], Some("first\nsecond")),
                    answer("size", &[], Some("custom")),
                ]
            )
            .unwrap_err()
            .code,
        "invalid_answer"
    );
    assert_eq!(
        adapter
            .answer_question(
                native_meta,
                native,
                vec![
                    answer("color", &["Blue"], None),
                    answer("notes", &[], Some("first\nsecond")),
                    answer("size", &[], Some("custom")),
                ]
            )
            .unwrap_err()
            .code,
        "delivery_unknown"
    );

    let mut form_answers = vec![
        answer("name", &[], Some("Matou")),
        answer("regions", &["west", "north"], None),
        answer("transport", &["ship"], None),
        answer("confirmed", &["true"], None),
        answer("weight", &[], Some("7")),
        answer("comment", &[], None),
    ];
    assert_eq!(
        adapter
            .answer_question(form_meta, form, form_answers[1..].to_vec())
            .unwrap_err()
            .code,
        "invalid_answer"
    );
    form_answers[4] = answer("weight", &[], Some("17"));
    assert_eq!(
        adapter
            .answer_question(form_meta, form, form_answers.clone())
            .unwrap_err()
            .code,
        "invalid_answer"
    );
    form_answers[4] = answer("weight", &[], Some("7"));
    assert_eq!(
        adapter
            .answer_question(form_meta, form, form_answers)
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    assert_eq!(
        adapter
            .cancel_question(cancel_meta, cancel)
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    let cards = approvals(&events);
    let (meta, approval) = cards["commandExecution"];
    assert_eq!(
        adapter
            .answer_approval(
                meta,
                approval,
                ApprovalDecision::Deny {
                    option_id: Some("decline".into()),
                    message: None,
                }
            )
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    let resolutions = read_until(&mut adapter, |e| {
        matches!(
            e, ConversationEvent::RequestResolved { request_id, .. } if request_id == approval
        )
    });
    assert!(resolutions.iter().any(|frame| matches!(&frame.event,
        ConversationEvent::RequestResolved { request_id, outcome: RequestOutcome::Cancelled } if request_id == cancel
    )));
    assert_eq!(
        adapter
            .cancel_question(cancel_meta, cancel)
            .unwrap_err()
            .code,
        "request_not_pending"
    );
    let frames = fixture.log();
    assert_eq!(frames.len(), 8);
    assert_eq!(frames[3]["id"], 52);
    assert_eq!(frames[3]["error"]["code"], -32601);
    assert_eq!(
        frames[4],
        json!({"id":"ask-1","result":{"answers":{
            "color":{"answers":["Blue"]}, "notes":{"answers":["first\nsecond"]}, "size":{"answers":["custom"]},
        }}})
    );
    assert_eq!(
        frames[5],
        json!({"id":51,"result":{"action":"accept","content":{
          "name":"Matou", "regions":["west","north"], "transport":"ship", "confirmed":true, "weight":7,
        }}})
    );
    assert_eq!(frames[6], json!({"id":53,"result":{"action":"cancel"}}));
    assert_eq!(frames[7], json!({"id":41,"result":{"decision":"decline"}}));
}

#[test]
fn worker_keeps_question_pending_after_validation_and_reports_cancel_in_order() {
    let fixture = Fixture::new("worker-form");
    let (worker, events) = ConversationWorker::spawn(
        fixture.spec.card_id.clone(),
        ProviderId::Codex,
        Box::new(fixture.adapter()),
    );
    worker
        .send_command(WorkerCommand::Start(fixture.spec.clone()))
        .unwrap();
    let startup = worker_until(&events, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::QuestionRequested { .. },
                ..
            })
        )
    });
    let WorkerEvent::Envelope(frame) = startup.last().unwrap() else {
        panic!()
    };
    let (meta, id, _) = question_cards(std::slice::from_ref(frame))[0];
    worker
        .send_command(WorkerCommand::AnswerQuestion {
            meta: meta.clone(),
            request_id: id.into(),
            answers: Vec::new(),
        })
        .unwrap();
    let rejected = worker_until(
        &events,
        |event| matches!(event, WorkerEvent::Error(ControllerError::Adapter(error)) if error.code == "invalid_answer"),
    );
    assert!(!rejected.iter().any(|event| matches!(
        event,
        WorkerEvent::Envelope(EventEnvelope {
            event: ConversationEvent::RequestResolved { .. },
            ..
        })
    )));
    worker
        .send_command(WorkerCommand::CancelQuestion {
            meta: meta.clone(),
            request_id: id.into(),
        })
        .unwrap();
    let notices = worker_until(&events, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::RequestResolved {
                    outcome: RequestOutcome::Cancelled,
                    ..
                },
                ..
            })
        )
    });
    let outcomes: Vec<_> = notices
        .iter()
        .filter_map(|notice| match notice {
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::RequestResolved { outcome, .. },
                ..
            }) => Some(*outcome),
            _ => None,
        })
        .collect();
    assert_eq!(
        outcomes,
        [RequestOutcome::DeliveryUnknown, RequestOutcome::Cancelled]
    );
    worker.shutdown().unwrap();
    assert_eq!(
        &fixture.log()[3..],
        &[json!({"id":51,"result":{"action":"cancel"}})]
    );
}

fn send_input(text: &str, intent: SendIntent) -> SendInput {
    SendInput {
        text: text.into(),
        attachments: Vec::new(),
        intent,
    }
}

#[test]
fn steers_and_interrupts_the_exact_turn_across_three_same_thread_resumes() {
    let fixture = Fixture::new("turns");
    let mut adapter = fixture.adapter();
    let mut old_request: Option<(EventMeta, String)> = None;
    assert_eq!(adapter.start(fixture.spec.clone()).unwrap(), "thread-1");
    for cycle in 0..4 {
        let ready = adapter.poll(WAIT).unwrap().remove(0);
        assert_eq!(ready.event, ConversationEvent::Ready);
        assert_eq!(ready.meta.session_id, "thread-1");
        assert_eq!(ready.meta.generation, 4 + cycle);
        if let Some((meta, request)) = &old_request {
            assert_eq!(
                adapter
                    .answer_approval(meta, request, approve("accept"))
                    .unwrap_err()
                    .code,
                "stale_generation"
            );
        }
        assert_eq!(
            adapter
                .send(send_input("hello\nfixture", SendIntent::NewTurn))
                .unwrap(),
            SendReceipt {
                accepted: true,
                destination: SendDestination::NewTurn,
            }
        );
        let events = read_until(&mut adapter, |e| {
            matches!(e, ConversationEvent::ApprovalRequested { .. })
        });
        assert!(!events.iter().any(|frame| matches!(&frame.event,
            ConversationEvent::MessageDelta { text, .. } if text == "stale replay"
        )));
        let (meta, request) = approvals(&events)["commandExecution"];
        assert_eq!(meta.generation, 4 + cycle);
        if old_request.is_none() {
            old_request = Some((meta.clone(), request.into()));
        }
        assert_eq!(
            adapter
                .answer_approval(meta, request, approve("accept"))
                .unwrap_err()
                .code,
            "delivery_unknown"
        );
        assert_eq!(
            adapter
                .send(send_input("current", SendIntent::SteerCurrent))
                .unwrap(),
            SendReceipt {
                accepted: true,
                destination: SendDestination::CurrentTurn,
            }
        );
        assert_eq!(
            adapter
                .send(send_input("later", SendIntent::QueueNext))
                .unwrap_err()
                .code,
            "unsupported"
        );
        adapter.interrupt().unwrap();
        let events = read_until(&mut adapter, |e| {
            matches!(
                e,
                ConversationEvent::TurnEnded {
                    reason: TurnEndReason::Interrupted,
                    ..
                }
            )
        });
        assert!(
            events
                .iter()
                .all(|frame| frame.meta.generation == 4 + cycle)
        );
        adapter.shutdown().unwrap();
        if cycle < 3 {
            assert_eq!(adapter.resume("thread-1".into()).unwrap(), "thread-1");
        }
    }
    let log = fixture.log();
    assert_eq!(log.len(), 28);
    assert_eq!(
        log.iter()
            .filter(|frame| frame["method"] == "thread/resume")
            .count(),
        3
    );
    assert_eq!(
        log.iter()
            .filter(|frame| frame["method"] == "turn/start")
            .count(),
        4
    );
    assert_eq!(
        log.iter()
            .filter(|frame| frame["id"] == 41 && frame.get("result").is_some())
            .count(),
        4
    );
    for frame in log.iter().filter(|frame| frame["method"] == "turn/start") {
        assert_eq!(
            frame["params"],
            json!({
                "threadId":"thread-1","input":[{"type":"text","text":"hello\nfixture","text_elements":[]}],
            })
        );
    }
    for frame in log.iter().filter(|frame| frame["method"] == "turn/steer") {
        assert_eq!(
            frame["params"],
            json!({
                "threadId":"thread-1","expectedTurnId":"turn-1","input":[{"type":"text","text":"current","text_elements":[]}],
            })
        );
    }
    let interrupts: Vec<_> = log
        .iter()
        .filter(|frame| frame["method"] == "turn/interrupt")
        .collect();
    assert_eq!(interrupts.len(), 4);
    for frame in interrupts {
        assert_eq!(
            frame["params"],
            json!({"threadId":"thread-1","turnId":"turn-1"})
        );
    }
}

#[test]
fn needs_the_matching_turn_completion_to_confirm_interrupt_and_never_retries_an_unknown_start() {
    let fixture = Fixture::new("stop-unconfirmed");
    let mut adapter = fixture
        .adapter()
        .with_timeouts(STARTUP, Duration::from_millis(120));
    adapter.start(fixture.spec.clone()).unwrap();
    adapter
        .send(send_input("start", SendIntent::NewTurn))
        .unwrap();
    assert_eq!(adapter.interrupt().unwrap_err().code, "stop_unconfirmed");
    assert_eq!(
        fixture
            .log()
            .iter()
            .filter(|frame| frame["method"] == "turn/interrupt")
            .count(),
        1
    );
    adapter.shutdown().unwrap();

    let fixture = Fixture::new("start-unconfirmed");
    let mut adapter = fixture
        .adapter()
        .with_timeouts(STARTUP, Duration::from_millis(120));
    adapter.start(fixture.spec.clone()).unwrap();
    assert_eq!(
        adapter
            .send(send_input("start", SendIntent::NewTurn))
            .unwrap_err()
            .code,
        "turn_start_unconfirmed"
    );
    assert_eq!(
        adapter
            .send(send_input("again", SendIntent::NewTurn))
            .unwrap_err()
            .code,
        "turn_start_unconfirmed"
    );
    assert_eq!(
        fixture
            .log()
            .iter()
            .filter(|frame| frame["method"] == "turn/start")
            .count(),
        1
    );
}

#[test]
fn does_not_turn_a_rejected_steer_into_a_new_model_request() {
    let fixture = Fixture::new("steer-race");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    adapter
        .send(send_input("start", SendIntent::NewTurn))
        .unwrap();
    assert_eq!(
        adapter
            .send(send_input("current", SendIntent::SteerCurrent))
            .unwrap_err()
            .code,
        "rpc_rejected"
    );
    let events = read_until(&mut adapter, |e| {
        matches!(e, ConversationEvent::TurnEnded { .. })
    });
    assert!(events.iter().any(|frame| matches!(
        frame.event,
        ConversationEvent::TurnEnded {
            reason: TurnEndReason::Completed,
            ..
        }
    )));
    assert_eq!(
        fixture
            .log()
            .iter()
            .filter(|frame| frame["method"] == "turn/start")
            .count(),
        1
    );
    assert_eq!(fixture.log().last().unwrap()["method"], "turn/steer");
}

#[test]
fn worker_keeps_a_terminal_running_after_the_root_turn_ends() {
    let fixture = Fixture::new("background");
    let (worker, events) = ConversationWorker::spawn(
        fixture.spec.card_id.clone(),
        ProviderId::Codex,
        Box::new(fixture.adapter()),
    );
    worker
        .send_command(WorkerCommand::Start(fixture.spec.clone()))
        .unwrap();
    worker_until(&events, |event| {
        matches!(
            event,
            WorkerEvent::State(EngineState::Ready { idle: true, .. })
        )
    });
    worker
        .send_command(WorkerCommand::Send(send_input(
            "run fixture",
            SendIntent::NewTurn,
        )))
        .unwrap();
    let busy = worker_until(&events, |event| {
        matches!(
            event,
            WorkerEvent::State(EngineState::Ready {
                idle: false,
                root_running: false,
                background_tasks: 1,
                ..
            })
        )
    });
    assert!(busy.iter().any(
        |event| matches!(event, WorkerEvent::Envelope(EventEnvelope {
        event: ConversationEvent::BackgroundTaskStarted { task_id, .. }, ..
    }) if task_id == "terminal:pty-1")
    ));
    assert!(busy.iter().all(|event| !matches!(
        event,
        WorkerEvent::State(EngineState::Ready { idle: true, .. })
    )));
    worker
        .send_command(WorkerCommand::Send(send_input("next", SendIntent::NewTurn)))
        .unwrap();
    let finished = worker_until(&events, |event| {
        matches!(
            event,
            WorkerEvent::State(EngineState::Ready {
                idle: true,
                background_tasks: 0,
                ..
            })
        )
    });
    assert!(finished.iter().any(
        |event| matches!(event, WorkerEvent::Envelope(EventEnvelope {
        event: ConversationEvent::BackgroundTaskEnded { task_id, status: ToolStatus::Failed }, ..
    }) if task_id == "terminal:pty-1")
    ));
    worker.shutdown().unwrap();
}

#[test]
fn reads_model_and_skill_directories_without_starting_a_turn() {
    let fixture = Fixture::new("normal");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    adapter.refresh_catalogs().unwrap();
    assert_eq!(adapter.model_ids(), ["fake-model"]);
    assert_eq!(
        adapter.list_commands(),
        [CommandDescriptor {
            name: "fixture-skill".into(),
            description: "Fixture skill".into()
        }]
    );
    let log = fixture.log();
    assert_eq!(log.len(), 5);
    assert_eq!(log[3]["method"], "model/list");
    assert_eq!(log[4]["method"], "skills/list");
    assert_eq!(log[4]["params"], json!({"cwds":[fixture.dir]}));
}

#[test]
fn permits_fresh_input_after_a_turn_ends_without_its_start_reply() {
    let fixture = Fixture::new("start-missing-reply-after-end");
    let mut adapter = fixture
        .adapter()
        .with_timeouts(STARTUP, Duration::from_millis(120));
    adapter.start(fixture.spec.clone()).unwrap();
    assert_eq!(
        adapter
            .send(send_input("first turn", SendIntent::NewTurn))
            .unwrap_err()
            .code,
        "turn_start_unconfirmed"
    );
    read_until(&mut adapter, |e| {
        matches!(e, ConversationEvent::TurnEnded { .. })
    });
    assert!(
        adapter
            .send(send_input("fresh turn", SendIntent::NewTurn))
            .unwrap()
            .accepted
    );
    assert_eq!(
        fixture
            .log()
            .iter()
            .filter(|frame| frame["method"] == "turn/start")
            .count(),
        2
    );
}

#[test]
fn requesting_review_after_full_access_sends_a_complete_permission_override() {
    let fixture = Fixture::new("settings");
    let mut adapter = fixture.adapter();
    adapter.set_permission_mode("fullAccess").unwrap();
    adapter.start(fixture.spec.clone()).unwrap();
    adapter.set_model("next-fixture-model").unwrap();
    adapter.set_permission_mode("approveForMe").unwrap();
    assert!(
        adapter
            .send(send_input("start", SendIntent::NewTurn))
            .unwrap()
            .accepted
    );
    let log = fixture.log();
    assert_eq!(log[2]["params"]["approvalPolicy"], "never");
    assert_eq!(log[2]["params"]["sandbox"], "danger-full-access");
    assert_eq!(log[3]["params"]["approvalPolicy"], "on-request");
    assert_eq!(
        log[3]["params"]["sandboxPolicy"],
        json!({"type":"workspaceWrite"})
    );
    assert_eq!(log[3]["params"]["approvalsReviewer"], "auto_review");
    assert_eq!(log[3]["params"]["model"], "next-fixture-model");
}
