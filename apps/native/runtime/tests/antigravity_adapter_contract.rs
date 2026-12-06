#[path = "support/antigravity_fake_agent.rs"]
mod fake_agent;

use std::time::{Duration, Instant};

use matou_native_runtime::conversation::{
    Adapter, ApprovalDecision, ControllerError, ConversationEvent as Event, ConversationWorker,
    EngineState, EventEnvelope, MessageRole, ProviderId, QuestionAnswer, SendDestination,
    SendInput, SendIntent, StartSpec, Timeline, TimelineKind, ToolStatus, TurnEndReason,
    WorkerCommand, WorkerEvent, antigravity::AntigravityAdapter,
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

fn permissions_preserve_option_ids_and_answer_each_request_once() {
    let mut adapter = adapter("permissions");
    adapter.start(spec(7)).unwrap();
    adapter.send(prompt(SendIntent::NewTurn)).unwrap();
    let events = read_until(&mut adapter, |events| {
        events
            .iter()
            .filter(|event| matches!(event.event, Event::ApprovalRequested { .. }))
            .count()
            == 4
    });
    let mut expired = None;
    for event in events {
        let Event::ApprovalRequested {
            request_id,
            input,
            options,
            supports_updated_input,
            ..
        } = event.event
        else {
            continue;
        };
        assert!(!supports_updated_input);
        assert_eq!(
            options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            ["provider/allow:once", "provider/deny:once"]
        );
        let decision = match input["item"].as_str().unwrap() {
            "allow" => ApprovalDecision::Allow {
                option_id: "provider/allow:once".into(),
                updated_input: None,
            },
            "deny" => ApprovalDecision::Deny {
                option_id: Some("provider/deny:once".into()),
                message: None,
            },
            "cancel" => ApprovalDecision::Cancel,
            "expired" => {
                expired = Some((event.meta, request_id));
                continue;
            }
            other => panic!("unexpected permission {other}"),
        };
        let invalid = ApprovalDecision::Allow {
            option_id: "provider/deny:once".into(),
            updated_input: None,
        };
        assert!(
            adapter
                .answer_approval(&event.meta, &request_id, invalid)
                .is_err()
        );
        adapter
            .answer_approval(&event.meta, &request_id, decision.clone())
            .unwrap();
        assert!(
            adapter
                .answer_approval(&event.meta, &request_id, decision)
                .is_err()
        );
    }
    let (meta, id) = expired.unwrap();
    let events = read_until(&mut adapter, |events| {
        events.iter().any(|e| {
            matches!(
                e.event,
                Event::TurnEnded {
                    reason: TurnEndReason::Completed,
                    ..
                }
            )
        })
    });
    assert!(events.iter().any(|e| matches!(&e.event,
        Event::RequestResolved { request_id, outcome: matou_native_runtime::conversation::RequestOutcome::Expired } if request_id == &id
    )));
    assert!(
        adapter
            .answer_approval(&meta, &id, ApprovalDecision::Cancel)
            .is_err()
    );
}

fn forms_validate_required_fields_and_keep_unsupported_schema_diagnostic() {
    let mut adapter = adapter("forms");
    adapter.start(spec(7)).unwrap();
    adapter.send(prompt(SendIntent::NewTurn)).unwrap();
    let question_event = |adapter: &mut AntigravityAdapter| {
        read_until(adapter, |events| {
            events
                .iter()
                .any(|e| matches!(e.event, Event::QuestionRequested { .. }))
        })
        .into_iter()
        .find_map(|e| match e.event {
            Event::QuestionRequested {
                request_id,
                questions,
            } => Some((e.meta, request_id, questions)),
            _ => None,
        })
        .unwrap()
    };
    let (meta, id, questions) = question_event(&mut adapter);
    let question = |id: &str| questions.iter().find(|q| q.id == id).unwrap();
    assert_eq!(question("route").options[1].id, "path-B");
    assert_eq!(question("route").options[1].label, "Path B");
    assert!(!question("route").multiple);
    assert!(question("extras").multiple);
    assert!(question("notes").allow_free_text && question("notes").required);
    assert!(!question("optional").required);
    assert!(adapter.answer_question(&meta, &id, vec![]).is_err());
    let answer = |id: &str, options: &[&str], text: Option<&str>| QuestionAnswer {
        question_id: id.into(),
        selected_option_ids: options.iter().map(|s| (*s).into()).collect(),
        free_text: text.map(str::to_owned),
    };
    let answers = vec![
        answer("route", &["path-B"], None),
        answer("extras", &["two", "one"], None),
        answer("notes", &[], Some("中文")),
    ];
    adapter
        .answer_question(&meta, &id, answers.clone())
        .unwrap();
    assert!(adapter.answer_question(&meta, &id, answers).is_err());
    let (meta, id, _) = question_event(&mut adapter);
    adapter.cancel_question(&meta, &id).unwrap();
    assert!(adapter.cancel_question(&meta, &id).is_err());
    let events = read_until(&mut adapter, |events| {
        events.iter().any(|e| {
            matches!(
                e.event,
                Event::TurnEnded {
                    reason: TurnEndReason::Completed,
                    ..
                }
            )
        })
    });
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, Event::Error { code, .. } if code == "unsupported"))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.event, Event::QuestionRequested { .. }))
    );
    assert!(
        adapter
            .take_diagnostics()
            .iter()
            .any(|d| d.method == "elicitation/create"
                && d.params["requestedSchema"]["properties"]["supplier"]["type"] == "future")
    );
}

fn command_catalog_exposes_only_executable_entries() {
    let mut adapter = adapter("catalog");
    adapter.start(spec(7)).unwrap();
    read_until(&mut adapter, |events| {
        events.iter().any(|e| matches!(e.event, Event::Ready))
    });
    assert_eq!(
        adapter
            .list_commands()
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["compact", "search"]
    );
    adapter
        .send(SendInput {
            text: "/search release notes".into(),
            ..prompt(SendIntent::NewTurn)
        })
        .unwrap();
    read_until(&mut adapter, |events| {
        events.iter().any(|e| {
            matches!(
                e.event,
                Event::TurnEnded {
                    reason: TurnEndReason::Completed,
                    ..
                }
            )
        })
    });
    assert!(adapter.list_commands().is_empty());
}

fn cancel_waits_for_the_prompt_terminal_and_expires_unanswered_permission() {
    let mut adapter = adapter("cancel");
    adapter.start(spec(7)).unwrap();
    assert_eq!(
        adapter
            .send(prompt(SendIntent::NewTurn))
            .unwrap()
            .destination,
        SendDestination::NewTurn
    );
    let events = read_until(&mut adapter, |events| {
        events
            .iter()
            .any(|e| matches!(e.event, Event::ApprovalRequested { .. }))
    });
    let (meta, id) = events
        .iter()
        .find_map(|e| match &e.event {
            Event::ApprovalRequested { request_id, .. } => Some((&e.meta, request_id)),
            _ => None,
        })
        .unwrap();
    for intent in [SendIntent::SteerCurrent, SendIntent::QueueNext] {
        assert_eq!(
            adapter.send(prompt(intent)).unwrap_err().code,
            "unsupported"
        );
    }
    assert_eq!(
        adapter.send(prompt(SendIntent::NewTurn)).unwrap_err().code,
        "turn_active"
    );

    let stopped_at = Instant::now();
    adapter.interrupt().unwrap();
    assert!(
        stopped_at.elapsed() >= Duration::from_millis(200),
        "the provider terminal was delayed"
    );
    assert!(
        adapter
            .answer_approval(meta, id, ApprovalDecision::Cancel)
            .is_err()
    );
    let stopped = adapter.poll(Duration::ZERO).unwrap();
    assert!(stopped.iter().any(|e| matches!(&e.event,
        Event::MessageDone { text, .. } if text == "provider received cancel")));
    assert!(stopped.iter().any(|e| matches!(&e.event,
        Event::RequestResolved { request_id, outcome: matou_native_runtime::conversation::RequestOutcome::Expired } if request_id == id)));
    assert_eq!(
        stopped
            .iter()
            .filter(|e| matches!(
                e.event,
                Event::TurnEnded {
                    reason: TurnEndReason::Interrupted,
                    ..
                }
            ))
            .count(),
        1
    );
    adapter.interrupt().unwrap();
    assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
}

fn worker_remains_unconfirmed_when_cancel_has_no_terminal_response() {
    let (worker, events) = ConversationWorker::spawn(
        spec(0).card_id,
        ProviderId::Antigravity,
        Box::new(adapter("cancel-timeout")),
    );
    let next = || events.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.send_command(WorkerCommand::Start(spec(0))).unwrap();
    loop {
        match next() {
            WorkerEvent::Envelope(EventEnvelope {
                event: Event::Ready,
                ..
            }) => break,
            WorkerEvent::Error(error) => panic!("{error}"),
            _ => {}
        }
    }
    worker
        .send_command(WorkerCommand::Send(prompt(SendIntent::NewTurn)))
        .unwrap();
    loop {
        match next() {
            WorkerEvent::Envelope(EventEnvelope {
                event: Event::ApprovalRequested { .. },
                ..
            }) => break,
            WorkerEvent::Error(error) => panic!("{error}"),
            _ => {}
        }
    }
    worker.send_command(WorkerCommand::Stop).unwrap();
    let mut unconfirmed = false;
    loop {
        match next() {
            WorkerEvent::State(EngineState::StopUnconfirmed) => unconfirmed = true,
            WorkerEvent::State(EngineState::Stopped) => {
                panic!("stop was confirmed without a provider terminal")
            }
            WorkerEvent::Error(ControllerError::Adapter(error)) => {
                assert_eq!(error.code, "stop_unconfirmed");
                assert!(unconfirmed);
                break;
            }
            _ => {}
        }
    }
    worker.shutdown().unwrap();
}

fn main() {
    fake_agent::run_child_if_requested();
    fake_agent::run_tests(&[
        (
            "cancel_waits_for_the_prompt_terminal_and_expires_unanswered_permission",
            cancel_waits_for_the_prompt_terminal_and_expires_unanswered_permission,
        ),
        (
            "worker_remains_unconfirmed_when_cancel_has_no_terminal_response",
            worker_remains_unconfirmed_when_cancel_has_no_terminal_response,
        ),
        (
            "command_catalog_exposes_only_executable_entries",
            command_catalog_exposes_only_executable_entries,
        ),
        (
            "permissions_preserve_option_ids_and_answer_each_request_once",
            permissions_preserve_option_ids_and_answer_each_request_once,
        ),
        (
            "forms_validate_required_fields_and_keep_unsupported_schema_diagnostic",
            forms_validate_required_fields_and_keep_unsupported_schema_diagnostic,
        ),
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
