#[path = "support/antigravity_fake_agent.rs"]
mod fake_agent;

use std::time::{Duration, Instant};

use matou_native_runtime::conversation::{
    Adapter, ApprovalDecision, ConversationEvent as Event, ConversationWorker, EventEnvelope,
    MessageRole, ProviderId, SendDestination, SendInput, SendIntent, StartSpec, Timeline,
    TimelineKind, ToolStatus, TurnEndReason, WorkerCommand, WorkerEvent,
    antigravity::AntigravityAdapter,
};

fn spec(generation: u64) -> StartSpec {
    StartSpec {
        provider: ProviderId::Antigravity,
        card_id: "acp-session-card".into(),
        generation,
        cwd: std::env::current_dir().unwrap(),
    }
}

fn adapter(scenario: &str) -> AntigravityAdapter {
    AntigravityAdapter::new(fake_agent::launch(scenario), spec(7))
}

fn read_until(
    adapter: &mut AntigravityAdapter,
    mut done: impl FnMut(&[EventEnvelope]) -> bool,
) -> Vec<EventEnvelope> {
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut events = Vec::new();
    loop {
        events.extend(adapter.poll(Duration::from_millis(50)).unwrap());
        if done(&events) {
            return events;
        }
        assert!(
            Instant::now() < deadline,
            "missing expected event: {events:#?}"
        );
    }
}

fn prompt(intent: SendIntent) -> SendInput {
    SendInput {
        text: "local fixture input".into(),
        attachments: vec![],
        intent,
    }
}

fn new_session_ready_and_identity() {
    let mut adapter = adapter("live");
    assert_eq!(adapter.start(spec(7)).unwrap(), "fake-session");
    let events = read_until(&mut adapter, |events| !events.is_empty());
    assert!(matches!(events[0].event, Event::Ready));
    assert_eq!(events[0].meta.provider, ProviderId::Antigravity);
    assert_eq!(events[0].meta.session_id, "fake-session");
    assert_eq!(events[0].meta.card_id, spec(7).card_id);
    assert_eq!(events[0].meta.generation, 7);
    assert_eq!(adapter.list_commands()[0].name, "compact");
    adapter.shutdown().unwrap();
}

fn failed_session_never_becomes_ready() {
    for (scenario, code) in [
        ("empty-id", "invalid_session_id"),
        ("no-session", "session_timeout"),
    ] {
        let mut adapter = adapter(scenario).with_startup_timeout(Duration::from_millis(550));
        let error = adapter.start(spec(7)).unwrap_err();
        assert_eq!(error.code, code, "{scenario}: {error}");
        assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
    }
}

fn prompt_maps_stream_tools_and_background_in_wire_order() {
    let mut adapter = adapter("live");
    adapter.start(spec(7)).unwrap();
    assert_eq!(
        adapter
            .send(prompt(SendIntent::QueueNext))
            .unwrap_err()
            .code,
        "unsupported"
    );
    assert_eq!(
        adapter
            .send(prompt(SendIntent::SteerCurrent))
            .unwrap_err()
            .code,
        "unsupported"
    );
    let receipt = adapter.send(prompt(SendIntent::NewTurn)).unwrap();
    assert!(receipt.accepted);
    assert_eq!(receipt.destination, SendDestination::NewTurn);
    assert!(adapter.send(prompt(SendIntent::NewTurn)).is_err());

    let events = read_until(&mut adapter, |events| {
        events
            .iter()
            .any(|e| matches!(&e.event, Event::BackgroundTaskEnded { .. }))
    });
    let event_index = |matches: fn(&Event) -> bool| {
        events
            .iter()
            .position(|e| matches(&e.event))
            .expect("missing lifecycle event")
    };
    let open = event_index(|e| matches!(e, Event::TurnStarted { .. }));
    let done = event_index(|e| {
        matches!(
            e,
            Event::TurnEnded {
                reason: TurnEndReason::Completed,
                ..
            }
        )
    });
    let bg = event_index(|e| matches!(e, Event::BackgroundTaskStarted { .. }));
    let bg_done = event_index(|e| {
        matches!(
            e,
            Event::BackgroundTaskEnded {
                status: ToolStatus::Succeeded,
                ..
            }
        )
    });
    assert!(open < bg && bg < done && done < bg_done);
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].meta.sequence < pair[1].meta.sequence)
    );
    assert!(
        events
            .iter()
            .all(|e| e.meta.session_id == "fake-session" && e.meta.generation == 7)
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, Event::MessageDelta { .. }))
            .count(),
        2
    );

    let mut timeline = Timeline::default();
    for event in events {
        timeline.apply(event);
    }
    assert!(timeline.page(0, 100).items.iter().any(|item| {
        matches!(&item.kind, TimelineKind::AssistantText { text, streaming: false } if text == "fixture fixture")
    }));
    assert!(timeline.page(0, 100).items.iter().any(|item| {
        matches!(&item.kind, TimelineKind::Tool { tool_id, status: Some(ToolStatus::Succeeded), .. } if tool_id == "command-1")
    }));
    assert!(
        adapter.list_commands().is_empty(),
        "an empty replacement clears the directory"
    );
    let raw = adapter.take_diagnostics();
    assert!(raw.iter().any(|m| m.method == "session/update"
        && m.params["update"]["sessionUpdate"] == "vendor_update"
        && m.params["update"]["token"] == "fixture"));
    assert!(raw.iter().any(|m| m.method == "_fixture/unknown"));
    assert!(
        raw.iter()
            .any(|m| m.method == "_fixture/request" && m.params["sample"] == true)
    );
    assert!(
        raw.iter()
            .any(|m| m.method == "session/update" && m.params["sessionId"] == "other-session")
    );
    adapter.shutdown().unwrap();
}

fn resume_uses_ack_bound_to_original_id() {
    let mut adapter = adapter("resume");
    assert_eq!(adapter.resume("existing".into()).unwrap(), "existing");
    let events = read_until(&mut adapter, |events| !events.is_empty());
    assert_eq!(events.len(), 1, "{events:#?}");
    assert!(matches!(events[0].event, Event::Ready));
    assert_eq!(events[0].meta.session_id, "existing");
    assert_eq!(adapter.list_commands()[0].name, "compact");
    adapter.shutdown().unwrap();
}

fn failed_recovery_is_explicit() {
    for (scenario, id) in [
        ("wrong-id", "existing"),
        ("no-recovery-capability", "existing"),
        ("resume-error", "existing"),
        ("resume", "  "),
    ] {
        let mut adapter = adapter(scenario);
        let error = adapter.resume(id.into()).unwrap_err();
        assert!(
            matches!(
                error.code.as_str(),
                "recovery_failed" | "invalid_session_id"
            ),
            "{scenario}: {error}"
        );
        assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
    }
}

fn load_replays_completed_history_once_per_adapter() {
    let mut adapter = adapter("load");
    assert_eq!(adapter.resume("existing".into()).unwrap(), "existing");
    let first = read_until(&mut adapter, |events| {
        events
            .iter()
            .any(|e| matches!(&e.event, Event::ToolEnded { .. }))
    });
    assert!(matches!(first[0].event, Event::Ready));
    assert!(!first.iter().any(|e| matches!(
        e.event,
        Event::TurnStarted { .. }
            | Event::TurnEnded { .. }
            | Event::BackgroundTaskStarted { .. }
            | Event::MessageDelta { .. }
    )));
    assert_eq!(
        first
            .iter()
            .filter(|e| matches!(&e.event, Event::MessageDone { .. }))
            .count(),
        3,
        "{first:#?}"
    );
    assert!(first.iter().any(|e| matches!(&e.event,
        Event::MessageDone { role: MessageRole::Assistant, text, .. } if text == "loaded loaded")));
    assert_eq!(
        first
            .iter()
            .filter(|e| matches!(&e.event, Event::ToolStarted { .. }))
            .count(),
        1
    );
    adapter.shutdown().unwrap();

    adapter.set_generation(8);
    adapter.resume("existing".into()).unwrap();
    let second = read_until(&mut adapter, |events| !events.is_empty());
    assert_eq!(second.len(), 1, "{second:#?}");
    assert!(matches!(second[0].event, Event::Ready));
    assert_eq!(second[0].meta.generation, 8);
    let old_answer =
        adapter.answer_approval(&first[0].meta, "old-request", ApprovalDecision::Cancel);
    assert_eq!(old_answer.unwrap_err().code, "stale_generation");
    adapter.shutdown().unwrap();
}

fn discards_frames_from_an_old_connection_generation() {
    let mut adapter = adapter("load");
    adapter.resume("existing".into()).unwrap();
    adapter.set_generation(8);
    assert!(adapter.poll(Duration::from_millis(60)).unwrap().is_empty());
    assert!(adapter.list_commands().is_empty());
    adapter.shutdown().unwrap();
}

fn worker_publishes_ready_for_the_opened_session() {
    let (worker, events) = ConversationWorker::spawn(
        spec(0).card_id,
        ProviderId::Antigravity,
        Box::new(adapter("live")),
    );
    worker.send_command(WorkerCommand::Start(spec(0))).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            WorkerEvent::Envelope(EventEnvelope {
                meta,
                event: Event::Ready,
            }) => {
                assert_eq!(meta.session_id, "fake-session");
                assert_ne!(meta.generation, 0);
                break;
            }
            WorkerEvent::Error(error) => panic!("{error}"),
            _ => {}
        }
    }
    worker.shutdown().unwrap();
}

fn main() {
    fake_agent::run_child_if_requested();
    fake_agent::run_tests(&[
        (
            "new_session_ready_and_identity",
            new_session_ready_and_identity,
        ),
        (
            "failed_session_never_becomes_ready",
            failed_session_never_becomes_ready,
        ),
        (
            "prompt_maps_stream_tools_and_background_in_wire_order",
            prompt_maps_stream_tools_and_background_in_wire_order,
        ),
        (
            "resume_uses_ack_bound_to_original_id",
            resume_uses_ack_bound_to_original_id,
        ),
        ("failed_recovery_is_explicit", failed_recovery_is_explicit),
        (
            "load_replays_completed_history_once_per_adapter",
            load_replays_completed_history_once_per_adapter,
        ),
        (
            "discards_frames_from_an_old_connection_generation",
            discards_frames_from_an_old_connection_generation,
        ),
        (
            "worker_publishes_ready_for_the_opened_session",
            worker_publishes_ready_for_the_opened_session,
        ),
    ]);
}
