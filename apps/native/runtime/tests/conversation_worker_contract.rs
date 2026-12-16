#![cfg(feature = "conversation-fake")]

use std::{
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, AdapterError, ApprovalDecision, CommandDescriptor, ControllerError, ConversationEvent,
    ConversationWorker, EngineState, EventEnvelope, EventMeta, ProviderId, QuestionAnswer,
    SendDestination, SendInput, SendIntent, SendReceipt, StartSpec, WorkerCommand, WorkerEvent,
    WorkerHandle, fake::FakeAdapter,
};

const EVENT_WAIT: Duration = Duration::from_secs(3);

fn spec(card_id: &str) -> StartSpec {
    StartSpec {
        provider: ProviderId::Claude,
        card_id: card_id.into(),
        generation: 0,
        cwd: ".".into(),
    }
}

fn input() -> SendInput {
    SendInput {
        text: "继续".into(),
        attachments: vec![],
        intent: SendIntent::NewTurn,
    }
}

fn spawn(card_id: &str, adapter: impl Adapter + 'static) -> (WorkerHandle, Receiver<WorkerEvent>) {
    ConversationWorker::spawn(card_id.into(), ProviderId::Claude, Box::new(adapter))
}

fn find_event(
    events: &Receiver<WorkerEvent>,
    timeout: Duration,
    matches: impl Fn(&WorkerEvent) -> bool,
) -> WorkerEvent {
    let deadline = Instant::now() + timeout;
    loop {
        let event = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("worker did not deliver the expected event");
        if matches(&event) {
            return event;
        }
        assert!(
            !matches!(event, WorkerEvent::Error(_)),
            "unexpected worker error: {event:?}"
        );
    }
}

fn start(handle: &WorkerHandle, events: &Receiver<WorkerEvent>, card_id: &str) -> EventMeta {
    handle
        .send_command(WorkerCommand::Start(spec(card_id)))
        .unwrap();
    let WorkerEvent::Envelope(ready) = find_event(events, EVENT_WAIT, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::Ready,
                ..
            })
        )
    }) else {
        unreachable!()
    };
    assert_eq!(ready.meta.card_id, card_id);
    assert_eq!(ready.meta.provider, ProviderId::Claude);
    assert!(!ready.meta.session_id.is_empty());
    ready.meta
}

fn approval(events: &Receiver<WorkerEvent>) -> EventMeta {
    let WorkerEvent::Envelope(request) = find_event(events, EVENT_WAIT, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::ApprovalRequested { .. },
                ..
            })
        )
    }) else {
        unreachable!()
    };
    request.meta
}

fn send_receipt(handle: &WorkerHandle, events: &Receiver<WorkerEvent>) {
    handle.send_command(WorkerCommand::Send(input())).unwrap();
    assert_eq!(
        find_event(events, EVENT_WAIT, |event| matches!(
            event,
            WorkerEvent::Receipt(_)
        )),
        WorkerEvent::Receipt(SendReceipt {
            accepted: true,
            destination: SendDestination::NewTurn,
        })
    );
}

fn state(events: &Receiver<WorkerEvent>, expected: EngineState, timeout: Duration) {
    find_event(events, timeout, |event| {
        *event == WorkerEvent::State(expected)
    });
}

fn error(events: &Receiver<WorkerEvent>, expected: ControllerError) {
    find_event(events, EVENT_WAIT, |event| {
        *event == WorkerEvent::Error(expected.clone())
    });
}

#[test]
fn the_worker_rejects_sends_after_stop_and_old_answers_after_restart() {
    let card_id = "worker-contract-restart";
    let adapter = FakeAdapter::scripted(vec![ConversationEvent::ApprovalRequested {
        tool_id: None,
        request_id: "reuse".into(),
        tool: "Edit".into(),
        input: serde_json::json!({}),
        options: vec![],
        supports_updated_input: false,
    }]);
    let calls = adapter.calls();
    let source_events = adapter.event_sender();
    let (handle, events) = spawn(card_id, adapter);

    let first = start(&handle, &events, card_id);
    let old_approval = approval(&events);
    send_receipt(&handle, &events);
    handle.send_command(WorkerCommand::Stop).unwrap();
    state(&events, EngineState::Stopping, EVENT_WAIT);
    state(&events, EngineState::Stopped, EVENT_WAIT);
    handle.send_command(WorkerCommand::Send(input())).unwrap();
    error(&events, ControllerError::NotReady(EngineState::Stopped));
    assert_eq!(calls.lock().unwrap().sent, vec![input()]);

    let second = start(&handle, &events, card_id);
    let new_approval = approval(&events);
    assert_eq!(first.session_id, second.session_id);
    assert!(second.generation > first.generation);
    assert_eq!(old_approval.sequence, new_approval.sequence);
    let message = |mut meta: EventMeta, item_id: &str| {
        meta.sequence = 20;
        EventEnvelope {
            meta,
            event: ConversationEvent::MessageDelta {
                turn_id: "turn-a".into(),
                item_id: item_id.into(),
                text: "片段".into(),
            },
        }
    };
    let current_message = message(second, "current");
    source_events.send(message(first, "stale")).unwrap();
    source_events.send(current_message.clone()).unwrap();
    let delta = find_event(&events, EVENT_WAIT, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::MessageDelta { .. },
                ..
            })
        )
    });
    assert_eq!(delta, WorkerEvent::Envelope(current_message));

    let answer = |meta| WorkerCommand::AnswerApproval {
        meta,
        request_id: "reuse".into(),
        decision: ApprovalDecision::Cancel,
    };
    handle.send_command(answer(old_approval)).unwrap();
    error(&events, ControllerError::StaleGeneration);
    assert!(calls.lock().unwrap().approvals.is_empty());

    handle.send_command(answer(new_approval.clone())).unwrap();
    state(
        &events,
        EngineState::Ready {
            idle: true,
            root_running: false,
            waiting: false,
            background_tasks: 0,
        },
        EVENT_WAIT,
    );
    assert_eq!(
        calls.lock().unwrap().approvals,
        vec![(new_approval, "reuse".into(), ApprovalDecision::Cancel)]
    );
    handle.shutdown().unwrap();
    assert_eq!(
        handle.send_command(WorkerCommand::Poll),
        Err(ControllerError::WorkerGone)
    );
}

#[test]
fn a_card_has_one_worker_and_other_cards_can_start_independently() {
    let card_id = "worker-contract-exclusive";
    let (one, events_one) = spawn(card_id, FakeAdapter::scripted(vec![]));
    let original = start(&one, &events_one, card_id);

    let (duplicate, duplicate_events) = spawn(card_id, FakeAdapter::scripted(vec![]));
    error(&duplicate_events, ControllerError::CardAlreadyOwned);
    assert_eq!(
        duplicate.send_command(WorkerCommand::Poll),
        Err(ControllerError::WorkerGone)
    );

    let other_card = "worker-contract-neighbor";
    let (neighbor, neighbor_events) = spawn(other_card, FakeAdapter::scripted(vec![]));
    start(&neighbor, &neighbor_events, other_card);
    one.shutdown().unwrap();
    send_receipt(&neighbor, &neighbor_events);
    neighbor.shutdown().unwrap();

    let (reopened, reopened_events) = spawn(card_id, FakeAdapter::scripted(vec![]));
    let fresh = start(&reopened, &reopened_events, card_id);
    assert_ne!(original.generation, fresh.generation);
    reopened.shutdown().unwrap();
}

#[test]
fn a_stop_with_no_confirmation_expires_waiting_actions_and_does_not_block_another_card() {
    let card_id = "worker-contract-slow-stop";
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let gate = StopGate {
        entered: entered_tx,
        release: release_rx,
    };
    let probe = ProbeAdapter {
        stop_gate: Some(gate),
        omit_interrupt_end: true,
        ..ProbeAdapter::new(vec![ConversationEvent::ApprovalRequested {
            tool_id: None,
            request_id: "pending".into(),
            tool: "Edit".into(),
            input: serde_json::json!({}),
            options: vec![],
            supports_updated_input: false,
        }])
    };
    let calls = probe.fake.calls();
    let (handle, events) = spawn(card_id, probe);
    start(&handle, &events, card_id);
    let pending = approval(&events);
    send_receipt(&handle, &events);
    find_event(&events, EVENT_WAIT, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::TurnStarted { .. },
                ..
            })
        )
    });
    let stop_requested = Instant::now();

    handle.send_command(WorkerCommand::Stop).unwrap();
    state(&events, EngineState::Stopping, EVENT_WAIT);
    entered.recv_timeout(EVENT_WAIT).unwrap();
    handle
        .send_command(WorkerCommand::AnswerApproval {
            meta: pending,
            request_id: "pending".into(),
            decision: ApprovalDecision::Cancel,
        })
        .unwrap();
    error(
        &events,
        ControllerError::Request(matou_native_runtime::conversation::RequestError::NotPending),
    );
    assert!(calls.lock().unwrap().approvals.is_empty());

    let other_card = "worker-contract-neighbor-during-stop";
    let (neighbor, neighbor_events) = spawn(other_card, FakeAdapter::scripted(vec![]));
    start(&neighbor, &neighbor_events, other_card);
    send_receipt(&neighbor, &neighbor_events);
    neighbor.shutdown().unwrap();

    state(
        &events,
        EngineState::StopUnconfirmed,
        Duration::from_secs(7),
    );
    assert!(stop_requested.elapsed() >= Duration::from_secs(5));
    handle.send_command(WorkerCommand::Send(input())).unwrap();
    error(
        &events,
        ControllerError::NotReady(EngineState::StopUnconfirmed),
    );

    release.send(()).unwrap();
    find_event(&events, EVENT_WAIT, |event| {
        assert!(
            !matches!(
                event,
                WorkerEvent::Envelope(EventEnvelope {
                    event: ConversationEvent::TurnStoppedLocally { .. },
                    ..
                })
            ),
            "a stop that timed out must not be backfilled as a local turn end"
        );
        *event == WorkerEvent::State(EngineState::Stopped)
    });
    handle.shutdown().unwrap();
}

#[test]
fn confirmed_user_stop_uses_the_provider_end_or_emits_one_local_end() {
    for omit_interrupt_end in [false, true] {
        let card_id = format!("worker-contract-stop-origin-{omit_interrupt_end}");
        let probe = ProbeAdapter {
            omit_interrupt_end,
            ..ProbeAdapter::new(vec![])
        };
        let (handle, events) = spawn(&card_id, probe);
        let identity = start(&handle, &events, &card_id);
        send_receipt(&handle, &events);
        let WorkerEvent::Envelope(started) = find_event(&events, EVENT_WAIT, |event| {
            matches!(
                event,
                WorkerEvent::Envelope(EventEnvelope {
                    event: ConversationEvent::TurnStarted { .. },
                    ..
                })
            )
        }) else {
            unreachable!();
        };
        handle.send_command(WorkerCommand::Stop).unwrap();
        let mut terminal = Vec::new();
        loop {
            match events.recv_timeout(EVENT_WAIT).unwrap() {
                WorkerEvent::Envelope(event) => terminal.push(event),
                WorkerEvent::State(EngineState::Stopped) => break,
                WorkerEvent::Error(error) => panic!("{error}"),
                _ => {}
            }
        }
        assert_eq!(terminal.len(), 1);
        let ended = terminal.pop().unwrap();
        assert_eq!(ended.meta.generation, identity.generation);
        assert!(ended.meta.sequence > started.meta.sequence);
        assert_eq!(
            ended.event,
            if omit_interrupt_end {
                ConversationEvent::TurnStoppedLocally {
                    turn_id: "turn-1".into(),
                }
            } else {
                ConversationEvent::TurnEnded {
                    turn_id: "turn-1".into(),
                    reason: matou_native_runtime::conversation::TurnEndReason::Interrupted,
                    detail: None,
                }
            }
        );
        handle.shutdown().unwrap();
    }
}

#[test]
fn an_empty_or_partial_frame_poll_returns_within_the_workers_budget() {
    let card_id = "worker-contract-partial-frame";
    let (input_tx, raw_input) = mpsc::channel();
    let (sample_tx, samples) = mpsc::channel();
    let probe = ProbeAdapter {
        partial: Some(PartialFrameProbe {
            raw_input,
            samples: sample_tx,
            buffer: Vec::new(),
        }),
        ..ProbeAdapter::new(vec![])
    };
    let (handle, events) = spawn(card_id, probe);
    start(&handle, &events, card_id);

    let check = |sample: PollSample| {
        assert!(sample.timeout <= Duration::from_millis(50));
        assert!(sample.elapsed < Duration::from_millis(100), "{sample:?}");
    };
    let empty = samples.recv_timeout(EVENT_WAIT).unwrap();
    assert!(!empty.has_partial_frame);
    check(empty);

    input_tx.send(b"{\"event\":".to_vec()).unwrap();
    handle.send_command(WorkerCommand::Poll).unwrap();
    let deadline = Instant::now() + EVENT_WAIT;
    loop {
        let sample = samples
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        let partial = sample.has_partial_frame;
        check(sample);
        if partial {
            break;
        }
    }
    send_receipt(&handle, &events);
    handle.shutdown().unwrap();
}

struct ProbeAdapter {
    fake: FakeAdapter,
    stop_gate: Option<StopGate>,
    partial: Option<PartialFrameProbe>,
    omit_interrupt_end: bool,
}

impl ProbeAdapter {
    fn new(events: Vec<ConversationEvent>) -> Self {
        Self {
            fake: FakeAdapter::scripted(events),
            stop_gate: None,
            partial: None,
            omit_interrupt_end: false,
        }
    }
}

struct StopGate {
    entered: Sender<()>,
    release: Receiver<()>,
}

struct PartialFrameProbe {
    raw_input: Receiver<Vec<u8>>,
    samples: Sender<PollSample>,
    buffer: Vec<u8>,
}

#[derive(Debug)]
struct PollSample {
    timeout: Duration,
    elapsed: Duration,
    has_partial_frame: bool,
}

impl Adapter for ProbeAdapter {
    fn set_generation(&mut self, generation: u64) {
        self.fake.set_generation(generation);
    }

    fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError> {
        self.fake.start(spec)
    }

    fn resume(&mut self, session_id: String) -> Result<String, AdapterError> {
        self.fake.resume(session_id)
    }

    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError> {
        self.fake.send(input)
    }

    fn answer_approval(
        &mut self,
        meta: &EventMeta,
        id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), AdapterError> {
        self.fake.answer_approval(meta, id, decision)
    }

    fn answer_question(
        &mut self,
        meta: &EventMeta,
        id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        self.fake.answer_question(meta, id, answers)
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        if self.omit_interrupt_end {
            Ok(())
        } else {
            self.fake.interrupt()
        }
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        self.fake.list_commands()
    }

    fn set_model(&mut self, model: &str) -> Result<(), AdapterError> {
        self.fake.set_model(model)
    }

    fn set_permission_mode(&mut self, mode: &str) -> Result<(), AdapterError> {
        self.fake.set_permission_mode(mode)
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        if let Some(gate) = self.stop_gate.take() {
            gate.entered.send(()).unwrap();
            let _ = gate.release.recv();
        }
        self.fake.shutdown()
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError> {
        let Some(probe) = self.partial.as_mut() else {
            return self.fake.poll(timeout);
        };
        let events = self.fake.poll(Duration::ZERO)?;
        if events.is_empty() && !timeout.is_zero() {
            let start = Instant::now();
            while let Ok(chunk) = probe
                .raw_input
                .recv_timeout(timeout.saturating_sub(start.elapsed()))
            {
                assert!(!chunk.contains(&b'\n'));
                probe.buffer.extend(chunk);
            }
            let _ = probe.samples.send(PollSample {
                timeout,
                elapsed: start.elapsed(),
                has_partial_frame: !probe.buffer.is_empty(),
            });
        }
        Ok(events)
    }
}

fn question_request() -> ConversationEvent {
    use matou_native_runtime::conversation::Question;
    ConversationEvent::QuestionRequested {
        tool_id: None,
        cancel_supported: true,
        request_id: "question".into(),
        questions: vec![Question {
            header: None,
            id: "subject".into(),
            prompt: "请选择范围".into(),
            options: vec![],
            multiple: false,
            allow_free_text: true,
            required: true,
        }],
    }
}

fn question_meta(events: &Receiver<WorkerEvent>) -> EventMeta {
    let WorkerEvent::Envelope(event) = find_event(events, EVENT_WAIT, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::QuestionRequested { .. },
                ..
            })
        )
    }) else {
        unreachable!()
    };
    event.meta
}

#[test]
fn cancelled_questions_have_an_authoritative_resolution_and_use_no_answer() {
    use matou_native_runtime::conversation::RequestOutcome;
    let card = "worker-contract-cancel-question";
    let adapter = FakeAdapter::scripted(vec![question_request()]);
    let calls = adapter.calls();
    let (handle, events) = spawn(card, adapter);
    start(&handle, &events, card);
    let meta = question_meta(&events);
    handle
        .send_command(WorkerCommand::CancelQuestion {
            meta: meta.clone(),
            request_id: "question".into(),
        })
        .unwrap();
    let resolved = find_event(&events, EVENT_WAIT, |event| {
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
    let mut timeline = matou_native_runtime::conversation::Timeline::default();
    timeline.apply(EventEnvelope {
        meta: meta.clone(),
        event: question_request(),
    });
    let WorkerEvent::Envelope(resolved) = resolved else {
        unreachable!()
    };
    assert_eq!(resolved.meta, meta);
    timeline.apply(resolved);
    assert!(matches!(
        timeline.items()[0].kind,
        matou_native_runtime::conversation::TimelineKind::Question {
            state: matou_native_runtime::conversation::RequestState::Cancelled,
            ..
        }
    ));
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.question_cancellations, [(meta, "question".into())]);
        assert!(calls.questions.is_empty());
    }
    handle.shutdown().unwrap();
}

#[test]
fn delivery_unknown_resolution_unlocks_input_while_timeline_keeps_uncertainty() {
    use matou_native_runtime::conversation::{RequestOutcome, RequestState, Timeline};
    let card = "worker-contract-delivery-unknown";
    let adapter = FakeAdapter::scripted(vec![question_request()]);
    let source_events = adapter.event_sender();
    let (handle, events) = spawn(card, adapter);
    let ready = start(&handle, &events, card);
    let request = question_meta(&events);
    source_events
        .send(EventEnvelope {
            meta: EventMeta {
                sequence: request.sequence + 1,
                ..request.clone()
            },
            event: ConversationEvent::RequestResolved {
                request_id: "question".into(),
                outcome: RequestOutcome::DeliveryUnknown,
            },
        })
        .unwrap();
    let resolved = find_event(&events, EVENT_WAIT, |event| {
        matches!(
            event,
            WorkerEvent::Envelope(EventEnvelope {
                event: ConversationEvent::RequestResolved {
                    outcome: RequestOutcome::DeliveryUnknown,
                    ..
                },
                ..
            })
        )
    });
    state(
        &events,
        EngineState::Ready {
            idle: true,
            root_running: false,
            waiting: false,
            background_tasks: 0,
        },
        EVENT_WAIT,
    );
    let mut timeline = Timeline::default();
    timeline.apply(EventEnvelope {
        meta: request,
        event: question_request(),
    });
    let WorkerEvent::Envelope(resolved) = resolved else {
        unreachable!()
    };
    timeline.apply(resolved);
    assert!(matches!(
        timeline.items()[0].kind,
        matou_native_runtime::conversation::TimelineKind::Question {
            state: RequestState::DeliveryUnknown,
            ..
        }
    ));
    assert_eq!(ready.provider, ProviderId::Claude);
    handle.shutdown().unwrap();
}

#[test]
fn unsupported_question_cancellation_keeps_the_original_question_answerable() {
    let card = "worker-contract-no-question-cancel";
    let adapter = ProbeAdapter::new(vec![question_request()]);
    let calls = adapter.fake.calls();
    let (handle, events) = spawn(card, adapter);
    start(&handle, &events, card);
    let meta = question_meta(&events);
    handle
        .send_command(WorkerCommand::CancelQuestion {
            meta: meta.clone(),
            request_id: "question".into(),
        })
        .unwrap();
    let result = find_event(&events, EVENT_WAIT, |event| {
        matches!(
            event,
            WorkerEvent::Error(_)
                | WorkerEvent::Envelope(EventEnvelope {
                    event: ConversationEvent::RequestResolved { .. },
                    ..
                })
        )
    });
    assert!(
        matches!(result, WorkerEvent::Error(ControllerError::Adapter(error)) if error.code == "unsupported")
    );
    assert!(calls.lock().unwrap().questions.is_empty());

    handle
        .send_command(WorkerCommand::AnswerQuestion {
            meta,
            request_id: "question".into(),
            answers: vec![QuestionAnswer {
                question_id: "subject".into(),
                selected_option_ids: vec![],
                free_text: Some("保留原文件".into()),
            }],
        })
        .unwrap();
    state(
        &events,
        EngineState::Ready {
            idle: true,
            root_running: false,
            waiting: false,
            background_tasks: 0,
        },
        EVENT_WAIT,
    );
    assert_eq!(calls.lock().unwrap().questions.len(), 1);
    handle.shutdown().unwrap();
}
