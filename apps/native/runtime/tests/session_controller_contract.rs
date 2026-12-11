#![cfg(feature = "conversation-fake")]

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, ConversationEvent, EngineState, ProviderId, SendInput, SendIntent, StartSpec,
    TurnEndReason, WorkerCommand, WorkerEvent, ConversationWorker,
    fake::{FakeAdapter, controller_contract},
    dsh::{DshAdapter, DshLaunch},
};

fn dsh_fixture() -> DshLaunch {
    let mut env = BTreeMap::new();
    env.insert("MATOU_DSH_FIXTURE_MODE".into(), "status-before-turn".into());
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

fn dsh_spec(card_id: &str) -> StartSpec {
    StartSpec {
        provider: ProviderId::Dsh,
        card_id: card_id.into(),
        generation: 0,
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
    }
}

fn next_worker_event(events: &Receiver<WorkerEvent>, deadline: Instant) -> WorkerEvent {
    events
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .expect("worker did not deliver the expected DSH event")
}

#[test]
fn ready_binds_to_the_card_and_send_forwards_the_complete_input() {
    controller_contract::ready_binds_to_the_card_and_send_forwards_the_complete_input();
}

#[test]
fn poll_deduplicates_source_sequences_without_losing_out_of_order_items() {
    controller_contract::poll_deduplicates_source_sequences_without_losing_out_of_order_items();
}

#[test]
fn stop_expires_pending_approval_before_the_adapter_can_be_interrupted() {
    controller_contract::stop_expires_pending_approval_before_the_adapter_can_be_interrupted();
}

#[test]
fn approval_checks_generation_and_full_identity_before_delivering_once() {
    controller_contract::approval_checks_generation_and_full_identity_before_delivering_once();
}

#[test]
fn question_answers_are_delivered_only_to_the_matching_request() {
    controller_contract::question_answers_are_delivered_only_to_the_matching_request();
}

#[test]
fn delivery_unknown_releases_waiting_but_preserves_request_state() {
    controller_contract::delivery_unknown_releases_waiting_but_preserves_request_state();
}

#[test]
fn mode_selection_is_locked_while_the_engine_is_live() {
    controller_contract::mode_selection_is_locked_while_the_engine_is_live();
}

#[test]
fn dsh_status_before_turn_ends_with_an_idle_controller() {
    let card_id = "controller-contract-dsh-status-before-turn";
    let adapter = DshAdapter::new(dsh_fixture(), dsh_spec(card_id));
    let (worker, events) = ConversationWorker::spawn(
        card_id.into(),
        ProviderId::Dsh,
        Box::new(adapter),
    );
    worker
        .send_command(WorkerCommand::Start(dsh_spec(card_id)))
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match next_worker_event(&events, deadline) {
            WorkerEvent::Envelope(envelope) if envelope.event == ConversationEvent::Ready => break,
            WorkerEvent::Error(error) => panic!("DSH controller failed to start: {error:?}"),
            _ => {}
        }
    }

    worker
        .send_command(WorkerCommand::Send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        }))
        .unwrap();

    let expected = EngineState::Ready {
        waiting: false,
        idle: true,
        root_running: false,
        background_tasks: 0,
    };
    let mut started = None;
    let mut ended = None;
    loop {
        match next_worker_event(&events, deadline) {
            WorkerEvent::Envelope(envelope) => match envelope.event {
                ConversationEvent::TurnStarted { turn_id } => started = Some(turn_id),
                ConversationEvent::TurnEnded {
                    turn_id, reason, ..
                } => ended = Some((turn_id, reason)),
                _ => {}
            },
            WorkerEvent::State(state)
                if state == expected && started.is_some() && ended.is_some() =>
            {
                break;
            }
            WorkerEvent::Error(error) => panic!("DSH controller emitted an error: {error:?}"),
            _ => {}
        }
    }

    assert_eq!(started.as_deref(), Some("1"));
    assert_eq!(ended, Some(("1".into(), TurnEndReason::Completed)));
    worker.shutdown().unwrap();
}

#[test]
fn fake_interrupt_ends_the_active_turn_with_its_original_identity() {
    let mut fake = FakeAdapter::scripted(vec![ConversationEvent::TurnStarted {
        turn_id: "turn-a".into(),
    }]);
    fake.set_generation(8);
    let session_id = fake
        .start(StartSpec {
            provider: ProviderId::Claude,
            card_id: "card-a".into(),
            generation: 8,
            cwd: ".".into(),
        })
        .unwrap();
    let initial = fake.poll(Duration::ZERO).unwrap();
    assert_eq!(initial[0].event, ConversationEvent::Ready);
    assert_eq!(initial[1].meta.sequence, 1);

    fake.interrupt().unwrap();
    let events = fake.poll(Duration::ZERO).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].event,
        ConversationEvent::TurnEnded {
            detail: None,
            turn_id: "turn-a".into(),
            reason: TurnEndReason::Interrupted,
        }
    );
    assert_eq!(events[0].meta.provider, ProviderId::Claude);
    assert_eq!(events[0].meta.card_id, "card-a");
    assert_eq!(events[0].meta.session_id, session_id);
    assert_eq!(events[0].meta.generation, 8);
    assert_eq!(events[0].meta.sequence, 2);
}
