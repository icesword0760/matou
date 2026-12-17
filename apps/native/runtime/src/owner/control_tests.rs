use super::*;
use conversation::composer::handoff::HandoffSnapshot;
use conversation::ProviderId::{Antigravity, Claude, Codex, Dsh};
use conversation::composer::handoff::Evidence::{Known, Unsupported};
use conversation::composer::{control::*, handoff::*, operation::Progress};

fn source() -> HandoffSnapshot {
    HandoffSnapshot {
        card: "a".into(),
        nonce: 3,
        generation: 1,
        root: "/project".into(),
        cwd: "/project".into(),
        route: "local".into(),
        identity: Identity::ResumeExpected("session".into()),
        verified: true,
        model: Known("one".into()),
        tier: Unsupported,
        permissions: Some(Permissions {
            writes: Default::default(),
            approver: "user".into(),
            approvals: Default::default(),
            constraints: Default::default(),
        }),
        draft: "new".into(),
        can_quiesce: true,
        can_settle_activity: true,
        turn: Known(Some("t".into())),
        queue: Known(vec!["q1".into(), "q2".into()]),
        goal: Known(Some("g".into())),
        pending: Known(vec![]),
        background: Unsupported,
        operations: Known(vec![]),
    }
}
fn target(s: &HandoffSnapshot) -> LaunchGuarantees {
    let mut target = s.clone();
    target.turn = Known(None);
    target.goal = Known(None);
    target.queue = Known(vec![]);
    LaunchGuarantees {
        target,
        destination: "terminal".into(),
        quiet: true,
        args_digest: [1; 32],
    }
}
#[test]
fn partial_withdrawal_never_releases_or_replays() {
    let mut s = source();
    let plan = target(&s);
    let confirmation = Confirmation::new(&s, &plan).unwrap();
    let mut switch = ControlSwitch::begin(&s, &plan, Some(confirmation)).unwrap();
    assert_eq!(switch.next(), Some(Step::Pause("g".into())));
    s.goal = Known(None);
    assert!(switch.record(Step::Pause("g".into()), &s));
    s.queue = Known(vec!["q2".into()]);
    assert!(switch.record(Step::Withdraw("q1".into()), &s));
    assert_eq!(switch.retained(), ["q1"]);
    assert!(!switch.record(Step::Withdraw("q2".into()), &s));
    assert_eq!(switch.next(), None);
    assert!(switch.release(&s, true).is_none());
    assert_eq!(switch.retained(), ["q1"]);
}
#[test]
fn busy_intent_is_never_retargeted() {
    for provider in [Claude, Codex, Antigravity, Dsh] {
        let profile = conversation::provider::ProviderProfile::for_provider(provider).unwrap();
        let mut worker = Vec::new();
        let actions =
            [SendIntent::SteerCurrent, SendIntent::QueueNext].map(|intent| ControlAction::Submit {
                op_id: format!("{intent:?}"),
                generation: "draft".into(),
                version: 1,
                intent,
                expected_turn: Some("t".into()),
            });
        let stop = ControlAction::Stop {
            op_id: "stop".into(),
            generation: 2,
            expected_turn: "t".into(),
        };
        let advertised = Capabilities {
            steer: profile.active_input == Some(SendIntent::SteerCurrent),
            ..Default::default()
        };
        for caps in [
            advertised,
            Capabilities {
                steer: true,
                queue: true,
                stop: true,
            },
        ] {
            for action in actions.iter().chain([&stop]) {
                for turn in [None, Some("other"), Some("t")] {
                    if let Some(command) = caps.route(action, 2, turn) {
                        worker.push(command);
                    }
                }
            }
        }
        let mut expected = vec![];
        if provider == Codex {
            expected.push(Dispatch::Send(SendIntent::SteerCurrent));
        }
        expected.extend([
            Dispatch::Send(SendIntent::SteerCurrent),
            Dispatch::Send(SendIntent::QueueNext),
            Dispatch::Stop,
        ]);
        assert_eq!(worker, expected);
    }
}
use matou_native_core::startup::{self, BootstrapResult};
use std::time::{Duration, Instant};

fn poll(card: &mut ConversationCard) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(card.state, EngineState::Ready { .. }) || card.pending.is_some() {
        assert!(Instant::now() < deadline, "worker did not settle");
        card.poll_events(false, 64);
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn fixture(root: &Path, id: &str) -> Result<ShellOwner> {
    let BootstrapResult::Writable {
        connection,
        ownership,
        ..
    } = startup::open(root, &Uuid::new_v4().to_string())?
    else {
        anyhow::bail!("expected writable test store");
    };
    let mut owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
    owner.conversation_fixtures = true;
    let record = ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation,
        ..Default::default()
    };
    record.save(root, id)?;
    let mut card = ConversationCard::local_fixture(
        StoredSession {
            id: id.into(),
            task_id: "task".into(),
            execution_context_id: "context".into(),
            kind: "shell".into(),
            status: "running".into(),
            title: "Submit".into(),
            title_source: None,
            provider_title: None,
            cwd: root.to_string_lossy().into_owned(),
            created_at: 1,
            updated_at: 1,
            last_activity_at: 1,
            archived_at: None,
            version: 1,
        },
        root.join("history"),
        &record,
        Some(conversation::fake::FakeAdapter::scripted(vec![])),
    )?;
    poll(&mut card);
    owner.conversation_modes.insert(id.into());
    owner.conversation_cards.insert(id.into(), card);
    Ok(owner)
}
fn submit_action(card: &ConversationCard, id: &str) -> ControlAction {
    ControlAction::Submit {
        op_id: id.into(),
        generation: card.draft.generation.clone(),
        version: card.draft.version,
        intent: SendIntent::NewTurn,
        expected_turn: None,
    }
}
#[test]
fn owner_disconnect_late_receipt_and_duplicate_do_not_resend() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    card.set_draft("first".into());
    let action = submit_action(card, "op");
    let generation = card.worker_generation;
    let session = card.identity.clone().unwrap();
    owner.conversation_control(id, action.clone())?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    let (_, rx) = mpsc::channel();
    let original = std::mem::replace(&mut card.pending.as_mut().unwrap().reply, rx);
    assert!(original.recv_timeout(Duration::from_secs(3))??.accepted);
    card.set_draft("second".into());
    card.poll_events(false, 64);
    assert_eq!(
        owner.conversation_control_state(id).unwrap().operations[0].progress,
        Progress::Unknown
    );
    let fact = |generation| ControlFact::Delivery {
        session: session.clone(),
        generation,
        op_id: "op".into(),
        destination: SendDestination::NewTurn,
        accepted: true,
    };
    assert!(owner.observe_control("other", fact(generation)).is_err());
    assert!(owner.observe_control(id, fact(generation + 1)).is_err());
    for _ in 0..2 {
        owner.observe_control(id, fact(generation))?;
    }
    owner.conversation_control(id, action)?;
    let card = &owner.conversation_cards[id];
    assert_eq!(card.draft.text, "second");
    assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 1);
    assert_eq!(
        owner.conversation_control_state(id).unwrap().operations[0].progress,
        Progress::Unknown
    );
    for _ in 0..2 {
        owner.observe_control(
            id,
            ControlFact::CheckedDelivery {
                session: session.clone(),
                generation,
                op_id: "op".into(),
                delivered: true,
            },
        )?;
    }
    assert_eq!(
        owner.conversation_control_state(id).unwrap().operations[0].progress,
        Progress::Applied
    );
    let card = &owner.conversation_cards[id];
    assert_eq!(card.draft.text, "second");
    assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 1);
    Ok(())
}
#[test]
fn owner_rejects_before_write_while_waiting_or_frozen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    card.set_draft("keep".into());
    let action = submit_action(card, "op");
    if let EngineState::Ready { waiting, .. } = &mut card.state {
        *waiting = true;
    }
    assert!(owner.conversation_control(id, action.clone()).is_err());
    let card = owner.conversation_cards.get_mut(id).unwrap();
    if let EngineState::Ready { waiting, .. } = &mut card.state {
        *waiting = false;
    }
    let mut s = source();
    s.card = id.clone();
    s.generation = card.worker_generation;
    s.identity = Identity::ResumeExpected(card.identity.clone().unwrap());
    s.draft = format!("{}:{}", card.draft.generation, card.draft.version);
    let s = target(&s).target;
    owner.begin_control_switch(id, &s, &target(&s), None)?;
    assert!(owner.conversation_control(id, action).is_err());
    assert!(
        owner
            .apply_conversation_action(dir.path(), id, ConversationAction::Retry)
            .is_err()
    );
    let card = &owner.conversation_cards[id];
    assert_eq!(card.draft.text, "keep");
    assert!(card.demo_calls.lock().unwrap().sent.is_empty());
    assert!(
        owner
            .conversation_cross_send(
                dir.path(),
                id,
                "x".into(),
                CrossCardSend {
                    text: "must not append".into(),
                    mode: crate::session::InputMode::Append,
                    submit: false,
                    generation: None,
                    draft_version: None
                }
            )
            .is_err()
    );
    let mut wrong = s.clone();
    wrong.nonce += 1;
    assert!(owner.cancel_control_switch(id, &wrong).is_err());
    assert!(owner.conversation_control_state(id).unwrap().frozen);
    owner.cancel_control_switch(id, &s)?;
    assert!(!owner.conversation_control_state(id).unwrap().frozen);
    Ok(())
}
#[test]
fn release_requires_ordered_proof_and_matching_resume() {
    let mut s = source();
    let plan = target(&s);
    let confirmation = Confirmation::new(&s, &plan);
    let mut drift = s.clone();
    drift.nonce += 1;
    assert!(ControlSwitch::begin(&drift, &plan, confirmation).is_none());
    let mut switch = ControlSwitch::begin(&s, &plan, Confirmation::new(&s, &plan)).unwrap();
    for step in [
        Step::Pause("g".into()),
        Step::Withdraw("q1".into()),
        Step::Withdraw("q2".into()),
        Step::Stop("t".into()),
    ] {
        assert_eq!(switch.next(), Some(step.clone()));
        match &step {
            Step::Pause(_) => s.goal = Known(None),
            Step::Withdraw(_) => {
                if let Known(q) = &mut s.queue {
                    q.remove(0);
                }
            }
            Step::Stop(_) => s.turn = Known(None),
        }
        assert!(switch.record(step, &s));
    }
    assert_eq!(switch.retained(), ["q1", "q2"]);
    assert!(switch.release(&s, false).is_none());
    assert!(switch.release(&s, true).is_some());
    assert_eq!(switch.admit(&plan.target, None), Gate::Block);
    assert!(switch.release(&s, true).is_none());
    assert_eq!(switch.verify(&plan), Gate::Allow);
    assert_eq!(switch.admit(&plan.target, None), Gate::Allow);
    let mut observed = plan.target.clone();
    observed.model = Known("different".into());
    assert_eq!(switch.admit(&observed, None), Gate::Confirm);
    let accepted = observed.clone();
    assert_eq!(switch.admit(&observed, Some(&accepted)), Gate::Allow);
    observed
        .permissions
        .as_mut()
        .unwrap()
        .writes
        .insert("extra".into());
    assert_eq!(switch.admit(&observed, Some(&accepted)), Gate::Block);
}
#[test]
fn checked_send_rejection_is_unsent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    card.set_draft("keep".into());
    // Owner believes it has a newer generation. The live worker must reject
    // before calling the adapter, without relying on a fabricated receipt.
    card.worker_generation += 1;
    card.ready_generation = Some(card.worker_generation);
    let action = submit_action(card, "reject");
    owner.conversation_control(id, action)?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    poll(card);
    assert!(card.demo_calls.lock().unwrap().sent.is_empty());
    assert_eq!(card.draft.text, "keep");
    assert_eq!(
        owner.conversation_control_state(id).unwrap().operations[0].progress,
        Progress::Rejected
    );
    Ok(())
}

#[test]
fn stop_and_busy_submit_need_real_binding() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    card.set_draft("keep".into());
    let mut s = source();
    s.card = id.clone();
    s.generation = card.worker_generation;
    s.identity = Identity::ResumeExpected(card.identity.clone().unwrap());
    s.draft = format!("{}:{}", card.draft.generation, card.draft.version);
    let generation = card.draft.generation.clone();
    let version = card.draft.version;
    if let EngineState::Ready {
        root_running, idle, ..
    } = &mut card.state
    {
        *root_running = true;
        *idle = false;
    }
    owner.observe_control(id, ControlFact::Activity(s.clone()))?;
    for intent in [SendIntent::QueueNext, SendIntent::SteerCurrent] {
        assert!(
            owner
                .conversation_control(
                    id,
                    ControlAction::Submit {
                        op_id: "busy".into(),
                        generation: generation.clone(),
                        version,
                        intent,
                        expected_turn: Some("t".into())
                    }
                )
                .is_err()
        );
    }
    for (g, t, code) in [
        (s.generation + 1, "t", "STALE_GENERATION"),
        (s.generation, "old", "STALE_GENERATION"),
        (s.generation, "t", "CONTROL_UNAVAILABLE"),
    ] {
        let result = owner.conversation_control(
            id,
            ControlAction::Stop {
                op_id: "stop".into(),
                generation: g,
                expected_turn: t.into(),
            },
        );
        assert_eq!(result.err().unwrap().0, code);
    }
    let card = &owner.conversation_cards[id];
    assert_eq!(card.draft.text, "keep");
    assert!(card.demo_calls.lock().unwrap().sent.is_empty());
    Ok(())
}

fn frozen_source(owner: &ShellOwner, id: &str) -> HandoffSnapshot {
    let card = &owner.conversation_cards[id];
    let mut s = target(&source()).target;
    s.card = id.into();
    s.generation = card.worker_generation;
    s.identity = Identity::ResumeExpected(card.identity.clone().unwrap());
    s.draft = format!("{}:{}", card.draft.generation, card.draft.version);
    s
}

#[test]
fn rework_checked_delivery_settles_once() -> Result<()> {
    for (delivered, edit) in [(true, false), (true, true), (false, false), (false, true)] {
        let dir = tempfile::tempdir()?;
        let id = &Uuid::new_v4().to_string();
        let mut owner = fixture(dir.path(), id)?;
        let card = owner.conversation_cards.get_mut(id).unwrap();
        card.set_draft("original".into());
        let action = submit_action(card, "lost");
        let generation = card.worker_generation;
        let session = card.identity.clone().unwrap();
        owner.conversation_control(id, action.clone())?;
        let card = owner.conversation_cards.get_mut(id).unwrap();
        let (_, rx) = mpsc::channel();
        let reply = std::mem::replace(&mut card.pending.as_mut().unwrap().reply, rx);
        assert!(reply.recv_timeout(Duration::from_secs(3))??.accepted);
        card.poll_events(false, 64);
        assert!(card.pending.is_none());
        assert_eq!(card.draft.text, "original");
        if edit {
            card.set_draft("new".into())
        }
        let version = card.draft.version;
        for confirmed in [delivered, delivered, !delivered] {
            owner.observe_control(
                id,
                ControlFact::CheckedDelivery {
                    session: session.clone(),
                    generation,
                    op_id: "lost".into(),
                    delivered: confirmed,
                },
            )?;
        }
        let state = owner.conversation_control(id, action)?;
        assert_eq!(
            state.operations[0].progress,
            if delivered {
                Progress::Applied
            } else {
                Progress::Rejected
            }
        );
        let card = &owner.conversation_cards[id];
        assert_eq!(
            card.draft.text,
            if edit {
                "new"
            } else if delivered {
                ""
            } else {
                "original"
            }
        );
        assert_eq!(
            owner
                .rejected_control_draft(id, "lost")
                .map(|d| d.text.as_str()),
            (!delivered).then_some("original")
        );
        let cleared = delivered && !edit;
        assert_eq!(card.draft.version, version + u64::from(cleared));
        let clears = owner
            .pending
            .iter()
            .filter(|event| match event {
                OwnerEvent::Conversation {
                    card_id,
                    update: ConversationUpdate::Draft(draft),
                } => card_id == id && draft.version == version + 1 && draft.text.is_empty(),
                _ => false,
            })
            .count();
        assert_eq!(clears, usize::from(cleared));
        assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 1);
    }
    Ok(())
}

#[test]
fn rework_acceptance_is_not_proof() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    card.set_draft("original".into());
    let action = submit_action(card, "accepted");
    let generation = card.worker_generation;
    let session = card.identity.clone().unwrap();
    owner.conversation_control(id, action)?;
    poll(owner.conversation_cards.get_mut(id).unwrap());
    assert_eq!(
        owner.conversation_control_state(id).unwrap().operations[0].progress,
        Progress::Accepted
    );
    owner.observe_control(
        id,
        ControlFact::CheckedDelivery {
            session,
            generation,
            op_id: "accepted".into(),
            delivered: false,
        },
    )?;
    let state = owner.conversation_control_state(id).unwrap();
    assert_eq!(state.operations[0].progress, Progress::Rejected);
    assert_eq!(state.operations[0].destination, None);
    assert_eq!(owner.conversation_cards[id].draft.text, "original");
    Ok(())
}

#[test]
fn rework_invalidation_keeps_watermark() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let s = frozen_source(&owner, id);
    owner.observe_control(id, ControlFact::Activity(s.clone()))?;
    owner
        .conversation_cards
        .get_mut(id)
        .unwrap()
        .controls
        .invalidate();
    assert!(
        owner
            .observe_control(id, ControlFact::Activity(s.clone()))
            .is_err()
    );
    assert!(
        owner
            .begin_control_switch(id, &s, &target(&s), None)
            .is_err()
    );
    Ok(())
}

#[test]
fn rework_frozen_queue_change_blocks_old_proof_and_keeps_withdrawals() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let mut s = frozen_source(&owner, id);
    s.queue = Known(vec!["z".into(), "a".into(), "b".into()]);
    let plan = target(&s);
    owner.observe_control(id, ControlFact::Activity(s.clone()))?;
    owner.begin_control_switch(id, &s, &plan, Confirmation::new(&s, &plan))?;
    for key in ["z", "a"] {
        if let Known(q) = &mut s.queue {
            q.remove(0);
        }
        assert!(
            owner
                .control_switch_mut(id, s.nonce)
                .unwrap()
                .record(Step::Withdraw(key.into()), &s)
        );
    }
    let mut changed = s.clone();
    changed.nonce += 1;
    changed.queue = Known(vec!["c".into()]);
    owner.observe_control(id, ControlFact::Activity(changed.clone()))?;
    assert!(
        owner
            .observe_control(id, ControlFact::Activity(s.clone()))
            .is_err()
    );
    assert!(
        owner
            .control_switch_mut(id, s.nonce)
            .is_none_or(|switch| switch.next().is_none())
    );
    assert!(owner.cancel_control_switch(id, &s).is_err());
    let mut aba = s.clone();
    aba.nonce += 2;
    owner.observe_control(id, ControlFact::Activity(aba.clone()))?;
    assert!(owner.cancel_control_switch(id, &changed).is_err());
    assert!(owner.cancel_control_switch(id, &s).is_err());
    owner.cancel_control_switch(id, &aba)?;
    let state = owner.conversation_control_state(id).unwrap();
    assert!(!state.frozen);
    assert_eq!(state.retained, ["z", "a"]);
    assert!(state.activity.as_ref() == Some(&aba));
    assert!(
        owner
            .observe_control(id, ControlFact::Activity(changed))
            .is_err()
    );
    Ok(())
}

#[test]
fn rework_new_activity_prevents_old_idle_release() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let s = frozen_source(&owner, id);
    owner.begin_control_switch(id, &s, &target(&s), None)?;
    let mut changed = s.clone();
    changed.nonce += 1;
    changed.goal = Known(Some("new".into()));
    owner.observe_control(id, ControlFact::Activity(changed.clone()))?;
    assert!(
        owner
            .control_switch_mut(id, s.nonce)
            .is_none_or(|switch| switch.release(&s, true).is_none())
    );
    assert!(
        owner
            .conversation_control_state(id)
            .unwrap()
            .activity
            .as_ref()
            == Some(&changed)
    );
    owner.cancel_control_switch(id, &changed)?;
    Ok(())
}

#[test]
fn rework_content_match_and_early_readback() -> Result<()> {
    for changed in [true, false] {
        let dir = tempfile::tempdir()?;
        let id = &Uuid::new_v4().to_string();
        let mut owner = fixture(dir.path(), id)?;
        let card = owner.conversation_cards.get_mut(id).unwrap();
        card.set_draft("original".into());
        let action = submit_action(card, "early");
        let generation = card.worker_generation;
        let session = card.identity.clone().unwrap();
        owner.conversation_control(id, action)?;
        if changed {
            owner.conversation_cards.get_mut(id).unwrap().draft.text = "different".into();
        }
        owner.observe_control(
            id,
            ControlFact::CheckedDelivery {
                session,
                generation,
                op_id: "early".into(),
                delivered: true,
            },
        )?;
        let card = owner.conversation_cards.get_mut(id).unwrap();
        let version = card.draft.version;
        poll(card);
        assert_eq!(card.draft.version, version);
        assert_eq!(card.draft.text, if changed { "different" } else { "" });
        assert_eq!(
            owner.conversation_control_state(id).unwrap().operations[0].progress,
            Progress::Applied
        );
    }
    Ok(())
}
#[test]
fn rework_frozen_invalidation_requires_fresh_readback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let s = frozen_source(&owner, id);
    owner.begin_control_switch(id, &s, &target(&s), None)?;
    owner
        .conversation_cards
        .get_mut(id)
        .unwrap()
        .controls
        .invalidate();
    assert!(owner.control_switch_mut(id, s.nonce).is_none());
    assert!(owner.cancel_control_switch(id, &s).is_err());
    assert!(
        owner
            .observe_control(id, ControlFact::Activity(s.clone()))
            .is_err()
    );
    let mut fresh = s.clone();
    fresh.nonce += 1;
    owner.observe_control(id, ControlFact::Activity(fresh.clone()))?;
    owner.cancel_control_switch(id, &fresh)?;
    assert!(
        owner
            .begin_control_switch(id, &s, &target(&s), None)
            .is_err()
    );
    owner.begin_control_switch(id, &fresh, &target(&fresh), None)?;
    owner.cancel_control_switch(id, &fresh)?;
    assert!(
        owner
            .begin_control_switch(id, &fresh, &target(&fresh), None)
            .is_err()
    );
    Ok(())
}

#[test]
fn rework_activity_before_engine_state_revokes_old_confirmation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let idle = frozen_source(&owner, id);
    owner.begin_control_switch(id, &idle, &target(&idle), None)?;
    let mut running = idle.clone();
    running.nonce += 1;
    running.turn = Known(Some("started-before-state".into()));
    // A trusted activity update races ahead of the worker's Ready state.
    assert!(
        owner
            .observe_control(id, ControlFact::Activity(running.clone()))
            .is_err()
    );
    assert!(owner.control_switch_mut(id, idle.nonce).is_none());
    assert!(owner.cancel_control_switch(id, &idle).is_err());
    let card = owner.conversation_cards.get_mut(id).unwrap();
    if let EngineState::Ready {
        root_running, idle, ..
    } = &mut card.state
    {
        *root_running = true;
        *idle = false;
    }
    running.nonce += 1;
    owner.observe_control(id, ControlFact::Activity(running.clone()))?;
    owner.cancel_control_switch(id, &running)?;
    assert!(!owner.conversation_control_state(id).unwrap().frozen);
    Ok(())
}

// Wait for the scripted adapter's real TurnEnded event, not merely the
// checked-send reply. Otherwise the worker's busy guard can hide a duplicate.
fn wait_for_idle_after_send(card: &mut ConversationCard) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut ended = false;
    loop {
        let updates = card.poll_events(false, 64);
        ended |= updates.iter().any(|u| {
            matches!(u, ConversationUpdate::Envelope(e)
            if matches!(e.event, conversation::ConversationEvent::TurnEnded{..}))
        });
        if ended
            && card.pending.is_none()
            && matches!(
                card.state,
                EngineState::Ready {
                    root_running: false,
                    waiting: false,
                    ..
                }
            )
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "worker did not finish the scripted turn"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn unsettled_send(owner: &mut ShellOwner, id: &str, progress: Progress) -> Result<ControlAction> {
    let card = owner.conversation_cards.get_mut(id).unwrap();
    card.set_draft("same".into());
    submit_current(owner, id, progress)
}

fn submit_current(owner: &mut ShellOwner, id: &str, progress: Progress) -> Result<ControlAction> {
    let action = submit_action(&owner.conversation_cards[id], "original");
    let state = owner.conversation_control(id, action.clone())?;
    if progress == Progress::Registered {
        assert_eq!(state.operations[0].progress, progress);
        return Ok(action);
    }
    let card = owner.conversation_cards.get_mut(id).unwrap();
    if progress == Progress::Unknown {
        let (_, rx) = mpsc::channel();
        let original = std::mem::replace(&mut card.pending.as_mut().unwrap().reply, rx);
        assert!(original.recv_timeout(Duration::from_secs(3))??.accepted);
    }
    wait_for_idle_after_send(card);
    assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 1);
    let state = owner.conversation_control(id, action.clone())?;
    assert_eq!(state.operations.len(), 1);
    assert_eq!(state.operations[0].progress, progress);
    Ok(action)
}

fn check_resubmission(progress: Progress, legacy: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    let action = unsettled_send(&mut owner, id, progress)?;
    let card = &owner.conversation_cards[id];
    let denied = if legacy {
        owner
            .apply_conversation_action(
                dir.path(),
                id,
                ConversationAction::SubmitDraft { operation: None,
                    generation: card.draft.generation.clone(),
                    version: card.draft.version,
                },
            )
            .is_err()
    } else {
        owner
            .conversation_control(id, submit_action(card, "second"))
            .is_err()
    };
    let card = owner.conversation_cards.get_mut(id).unwrap();
    poll(card);
    assert_eq!(
        card.demo_calls.lock().unwrap().sent.len(),
        1,
        "duplicate send after {progress:?}, legacy={legacy}"
    );
    assert!(denied);
    assert_eq!(card.draft.text, "same");
    let state = owner.conversation_control(id, action)?;
    assert!(state.blocked.is_some());
    assert_eq!(state.operations.len(), 1);
    assert_eq!(state.operations[0].progress, progress);
    Ok(())
}
#[test]
fn ac07_accepted_changed_op() -> Result<()> {
    check_resubmission(Progress::Accepted, false)
}
#[test]
fn ac07_unknown_changed_op() -> Result<()> {
    check_resubmission(Progress::Unknown, false)
}
#[test]
fn ac07_accepted_legacy_submit() -> Result<()> {
    check_resubmission(Progress::Accepted, true)
}
#[test]
fn ac07_unknown_legacy_submit() -> Result<()> {
    check_resubmission(Progress::Unknown, true)
}

#[test]
fn ac07_rejection_allows_explicit_retry() -> Result<()> {
    for progress in [Progress::Unknown, Progress::Accepted] {
        let dir = tempfile::tempdir()?;
        let id = &Uuid::new_v4().to_string();
        let mut owner = fixture(dir.path(), id)?;
        let original = unsettled_send(&mut owner, id, progress)?;
        let card = &owner.conversation_cards[id];
        owner.observe_control(
            id,
            ControlFact::CheckedDelivery {
                session: card.identity.clone().unwrap(),
                generation: card.worker_generation,
                op_id: "original".into(),
                delivered: false,
            },
        )?;
        let state = owner.conversation_control(id, original)?;
        assert_eq!(state.operations[0].progress, Progress::Rejected);
        assert!(state.blocked.is_none());
        let card = &owner.conversation_cards[id];
        assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 1);
        owner.conversation_control(id, submit_action(card, "retry"))?;
        let card = owner.conversation_cards.get_mut(id).unwrap();
        poll(card);
        assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 2);
        assert_eq!(
            owner.conversation_control_state(id).unwrap().operations[1].progress,
            Progress::Accepted
        );
    }
    Ok(())
}

#[test]
fn ac07_same_text_new_revision_and_other_card_are_independent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let id = &Uuid::new_v4().to_string();
    let mut owner = fixture(dir.path(), id)?;
    unsettled_send(&mut owner, id, Progress::Unknown)?;
    let other = Uuid::new_v4().to_string();
    let other_dir = tempfile::tempdir()?;
    let mut second = fixture(other_dir.path(), &other)?;
    let mut other_card = second.conversation_cards.remove(&other).unwrap();
    other_card.set_draft("same".into());
    owner.conversation_modes.insert(other.clone());
    owner.conversation_cards.insert(other.clone(), other_card);
    owner.conversation_control(
        &other,
        submit_action(&owner.conversation_cards[&other], "original"),
    )?;
    let other_card = owner.conversation_cards.get_mut(&other).unwrap();
    poll(other_card);
    assert_eq!(other_card.demo_calls.lock().unwrap().sent.len(), 1);
    for text in ["rewrite", "same"] {
        let draft = &owner.conversation_cards[id].draft;
        let updates = owner.apply_conversation_action(
            dir.path(),
            id,
            ConversationAction::EditDraft {
                view: Default::default(),
                generation: draft.generation.clone(),
                version: draft.version,
                request_id: None,
                edits: None,
                text: text.into(),
                composing: false,
            },
        )?;
        assert!(matches!(
            updates.as_slice(),
            [ConversationUpdate::DraftEdited { accepted: true, .. }]
        ));
    }
    let card = &owner.conversation_cards[id];
    assert_eq!(card.draft.text, "same");
    assert!(
        owner
            .conversation_control_state(id)
            .unwrap()
            .blocked
            .is_none()
    );
    owner.conversation_control(id, submit_action(card, "new"))?;
    let card = owner.conversation_cards.get_mut(id).unwrap();
    poll(card);
    assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 2);
    let state = owner.conversation_control_state(id).unwrap();
    assert_eq!(state.operations[0].progress, Progress::Unknown);
    assert_eq!(state.operations[1].progress, Progress::Accepted);
    Ok(())
}

fn quit_edit(owner: &mut ShellOwner, root: &Path, id: &str, text: &str) -> Result<()> {
    let draft = &owner.conversation_cards[id].draft;
    let updates = owner.apply_conversation_action(root, id, ConversationAction::EditDraft {
        view: Default::default(),
        generation: draft.generation.clone(),
        version: draft.version,
        request_id: Some(draft.version + 1),
        edits: Some(vec![crate::protocol::DraftEdit::Replace {
            start: 0, end: draft.text.len(), insert: text.len(), group: draft.version + 1,
            grouped: false,
        }]),
        text: text.into(),
        composing: false,
    })?;
    ensure!(matches!(updates.as_slice(),
        [ConversationUpdate::DraftEdited { accepted: true, draft, .. }] if draft.text == text));
    Ok(())
}

fn quit_pair(root: &Path) -> Result<(ShellOwner, String, String)> {
    // Worker ownership is process-wide, even for independent test databases.
    let a = Uuid::new_v4().to_string();
    let b = Uuid::new_v4().to_string();
    let mut owner = super::interrupted_switch_recovery_tests::open_owner_with_card(root, &a)?;
    owner.conversation_fixtures = true;
    owner.composer_v1 = true;
    owner.connection.execute("UPDATE sessions SET kind='codex' WHERE id=?1", [&a])?;
    owner.connection.execute(
        "INSERT INTO sessions (id,task_id,execution_context_id,kind,status,created_at,updated_at,last_activity_at)
         SELECT ?2,task_id,execution_context_id,kind,status,2,2,2 FROM sessions WHERE id=?1",
        (&a, &b),
    )?;
    for id in [a.as_str(), b.as_str()] {
        let identity = Uuid::new_v4().to_string();
        ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            identity: Some(identity.clone()),
            fixture_kind: Some("codex".into()),
            ..Default::default()
        }.save(root, id)?;
        owner.conversation_modes.insert(id.into());
        let card = owner.conversation_card(root, id)?;
        poll(card);
        ensure!(card.ready_identity_matches(id, Some(&identity)));
        owner.connection.execute(
            "INSERT INTO provider_bindings (id,session_id,provider,provider_session_id,resume_state,
             metadata_json,created_at,updated_at,validated_at) VALUES (?1,?1,'codex',?2,'available','{}',2,2,2)",
            (id, identity),
        )?;
        quit_edit(&mut owner, root, id, "same")?;
    }
    Ok((owner, a, b))
}

fn quit_unsettled(progress: Progress) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (mut owner, a, b) = quit_pair(root)?;
    submit_current(&mut owner, &a, progress)?;
    let card = &owner.conversation_cards[&a];
    ensure!(card.pending.is_some() == (progress == Progress::Registered));
    ensure!(card.has_unresolved_submit());
    let retry = ConversationAction::SubmitDraft {
        generation: card.draft.generation.clone(), version: card.draft.version, operation: None,
    };
    ensure!(owner.apply_conversation_action(root, &a, retry).is_err());
    owner.save_quit_drafts(root)?;
    ensure!(ConversationModeRecord::load(root, &b)?.draft.is_some_and(|d| d.text == "same"));
    ensure!(owner.conversation_cards[&b].demo_calls.lock().unwrap().sent.is_empty());
    ensure!(ConversationModeRecord::load(root, &a)?.draft.is_none(),
        "unexpected quit save for {progress:?}");
    Ok(())
}

#[test]
fn ac07_quit_registered() -> Result<()> {
    quit_unsettled(Progress::Registered)
}

#[test]
fn ac07_quit_accepted() -> Result<()> {
    quit_unsettled(Progress::Accepted)
}

#[test]
fn ac07_quit_unknown() -> Result<()> {
    quit_unsettled(Progress::Unknown)
}

#[test]
fn ac07_quit_rejected_and_rewritten_are_savable() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (mut owner, a, b) = quit_pair(root)?;
    submit_current(&mut owner, &a, Progress::Accepted)?;
    let card = &owner.conversation_cards[&a];
    owner.observe_control(&a, ControlFact::CheckedDelivery {
        session: card.identity.clone().unwrap(), generation: card.worker_generation,
        op_id: "original".into(), delivered: false,
    })?;
    ensure!(owner.conversation_control_state(&a).unwrap().operations[0].progress == Progress::Rejected);
    submit_current(&mut owner, &b, Progress::Unknown)?;
    for text in ["rewrite", "same"] {
        quit_edit(&mut owner, root, &b, text)?;
    }
    owner.save_quit_drafts(root)?;
    for id in [a.as_str(), b.as_str()] {
        let card = &owner.conversation_cards[id];
        ensure!(ConversationModeRecord::load(root, id)?.draft.is_some_and(|d|
            d.text == "same" && d.version == card.draft.version));
        assert_eq!(card.demo_calls.lock().unwrap().sent.len(), 1);
    }
    Ok(())
}

#[test]
fn ac07_quit_saved_choice_blocks_plain_submission_without_changing_text_version() -> Result<()> {
    use crate::protocol::{DraftChoice, DraftView};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (mut owner, a, b) = quit_pair(root)?;
    let draft = owner.conversation_cards[&a].draft.clone();
    let saved = DraftView {
        caret: Some(2),
        choice: Some(Box::new(DraftChoice {
            source: "user".into(), name: "report".into(), token: None, use_body: true,
        })),
    };
    let action = |generation: String, version, view| ConversationAction::SetDraftView {
        generation, version, view,
    };
    owner.apply_conversation_action(root, &a,
        action(draft.generation.clone(), draft.version, saved.clone()))?;
    for (generation, version) in [
        (draft.generation.clone(), draft.version - 1),
        (owner.conversation_cards[&b].draft.generation.clone(), draft.version),
    ] {
        owner.apply_conversation_action(root, &a, action(generation, version, DraftView::default()))?;
    }
    let submit = ConversationAction::SubmitDraft {
        generation: draft.generation, version: draft.version, operation: None,
    };
    ensure!(owner.apply_conversation_action(root, &a, submit).is_err());
    owner.save_quit_drafts(root)?;
    let restored = ConversationModeRecord::load(root, &a)?.draft.unwrap();
    assert_eq!((restored.version, restored.text, restored.view), (draft.version, draft.text, saved));
    ensure!(owner.conversation_cards[&a].demo_calls.lock().unwrap().sent.is_empty());
    Ok(())
}

#[test]
fn ac07_quit_control_handoff() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (mut owner, a, b) = quit_pair(root)?;
    let s = frozen_source(&owner, &a);
    owner.observe_control(&a, ControlFact::Activity(s.clone()))?;
    owner.begin_control_switch(&a, &s, &target(&s), None)?;
    ensure!(owner.control_switches.contains_key(&a) && owner.mode_switches.is_empty());
    owner.save_quit_drafts(root)?;
    ensure!(ConversationModeRecord::load(root, &b)?.draft.is_some());
    ensure!(ConversationModeRecord::load(root, &a)?.draft.is_none(), "control handoff saved");
    owner.cancel_control_switch(&a, &s)?;
    owner.save_quit_drafts(root)?;
    ensure!(ConversationModeRecord::load(root, &a)?.draft.is_some());
    Ok(())
}
