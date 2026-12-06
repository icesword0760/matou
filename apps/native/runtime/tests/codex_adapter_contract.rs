use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, ApprovalDecision, ControllerError, ConversationEvent, ConversationWorker,
    EventEnvelope, EventMeta, MessageRole, ProviderId, RequestOutcome, StartSpec, Timeline,
    TimelineKind, ToolStatus, TurnEndReason, WorkerCommand, WorkerEvent,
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
            ConversationEvent::TurnEnded { turn_id, reason } => {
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
