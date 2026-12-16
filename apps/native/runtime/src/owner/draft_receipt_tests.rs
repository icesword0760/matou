use super::*;
use std::time::{Duration, Instant};

fn poll_until(
    card: &mut ConversationCard,
    done: impl Fn(&ConversationCard) -> bool,
) -> Vec<ConversationUpdate> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut updates = Vec::new();
    while !done(card) {
        assert!(
            Instant::now() < deadline,
            "worker did not reach expected state"
        );
        updates.extend(card.poll_events(false, 64));
        if !done(card) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    updates
}

fn ready_card(root: &Path) -> Result<(ConversationCard, conversation::EventEnvelope)> {
    let stored = StoredSession {
        id: Uuid::new_v4().to_string(),
        task_id: "task".into(),
        execution_context_id: "context".into(),
        kind: "shell".into(),
        status: "running".into(),
        title: "Draft".into(),
        title_source: None,
        provider_title: None,
        cwd: root.to_string_lossy().into_owned(),
        created_at: 1,
        updated_at: 1,
        last_activity_at: 1,
        archived_at: None,
        version: 1,
    };
    let mut card = ConversationCard::local_fixture(
        stored,
        root.join("history"),
        &ConversationModeRecord::default(),
        Some(conversation::fake::FakeAdapter::scripted(vec![])),
    )?;
    let updates = poll_until(&mut card, |card| {
        matches!(card.state, EngineState::Ready { .. })
    });
    assert!(card.ready_identity_matches(&card.spec.card_id, None));
    card.set_draft("sent".into());
    let ready = updates
        .into_iter()
        .find_map(|update| match update {
            ConversationUpdate::Envelope(event)
                if matches!(event.event, conversation::ConversationEvent::Ready) =>
            {
                Some(event)
            }
            _ => None,
        })
        .expect("Ready must precede the first writable state");
    Ok((card, ready))
}

#[test]
fn ready_before_old_acceptance_preserves_same_version() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut card, mut ready) = ready_card(root.path())?;
    let original = card.draft.clone();
    card.submit(original.text.clone(), None, SendIntent::NewTurn, true)?;

    // Control only the event order. The checked send still returns its own receipt.
    let (events, receiver) = mpsc::channel();
    let _worker_events = std::mem::replace(&mut card.events, receiver);
    ready.meta.generation += 1;
    events
        .send(ConversationWorkerEvent::Envelope(ready))
        .unwrap();
    let updates = poll_until(&mut card, |card| card.pending.is_none());
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, ConversationUpdate::Receipt(r) if r.accepted))
    );
    assert_ne!(card.draft.generation, original.generation);
    assert_eq!(card.draft.text, original.text);
    assert_eq!(card.draft.version, original.version);
    Ok(())
}

#[test]
fn first_acceptance_clears_only_the_requested_unchanged_draft() -> Result<()> {
    for (clear, edit, expected) in [
        (true, false, ""),
        (true, true, "new"),
        (false, false, "sent"),
    ] {
        let root = tempfile::tempdir()?;
        let (mut card, _) = ready_card(root.path())?;
        let generation = card.draft.generation.clone();
        card.submit(card.draft.text.clone(), None, SendIntent::NewTurn, clear)?;
        if edit {
            card.set_draft("new".into());
        }
        let updates = poll_until(&mut card, |card| card.pending.is_none());
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ConversationUpdate::Receipt(r) if r.accepted))
        );
        assert_eq!(card.draft.generation, generation);
        assert_eq!(card.draft.text, expected);
        assert_eq!(
            updates
                .iter()
                .any(|u| matches!(u, ConversationUpdate::Draft(_))),
            expected.is_empty()
        );
    }
    Ok(())
}

#[test]
fn cross_card_receipt_status_is_independent_of_clearing() -> Result<()> {
    use DeliveryStatus::{Delivered, Queued, Unknown};
    for (reply, status, expected) in [
        (
            Ok(SendReceipt {
                accepted: true,
                destination: SendDestination::NewTurn,
            }),
            Ok(Delivered),
            "",
        ),
        (
            Ok(SendReceipt {
                accepted: true,
                destination: SendDestination::NextTurn,
            }),
            Ok(Queued),
            "",
        ),
        (
            Ok(SendReceipt {
                accepted: false,
                destination: SendDestination::NewTurn,
            }),
            Ok(Unknown),
            "sent",
        ),
        (Err(ControllerError::WorkerGone), Ok(Unknown), "sent"),
        (
            Err(ControllerError::StaleGeneration),
            Err(ConversationFault::STALE.0),
            "sent",
        ),
    ] {
        let root = tempfile::tempdir()?;
        let (mut card, _) = ready_card(root.path())?;
        let key = "delivery".to_owned();
        card.submit(
            card.draft.text.clone(),
            Some(key.clone()),
            SendIntent::NewTurn,
            true,
        )?;
        card.deliveries.push_back(ConversationDelivery {
            key,
            fingerprint: [0; 32],
            receipt: None,
        });
        // Supply outcomes the local adapter cannot produce through a checked new turn.
        let (sender, receiver) = mpsc::channel();
        card.pending.as_mut().unwrap().reply = receiver;
        sender.send(reply).unwrap();
        card.poll_events(false, 64);
        let receipt = card.deliveries.pop_front().unwrap().receipt.unwrap();
        assert_eq!(receipt.map(|r| r.status).map_err(|fault| fault.0), status);
        assert_eq!(card.draft.text, expected);
    }
    Ok(())
}

#[test]
fn ready_keeps_exact_joins_but_invalidates_edit_history() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut card, mut ready) = ready_card(root.path())?;
    card.set_draft("/project/src\n/project/src".into());
    card.append_offsets.push(8);
    let original = card.draft.clone();
    let (events, receiver) = mpsc::channel();
    let _worker_events = std::mem::replace(&mut card.events, receiver);
    ready.meta.generation += 1;
    events.send(ConversationWorkerEvent::Envelope(ready)).unwrap();
    poll_until(&mut card, |c| c.draft.generation != original.generation);
    assert_eq!(card.draft.version, original.version);
    assert_eq!(card.append_offsets, [8]);
    assert!(card.validate_draft(Some(&original.generation), Some(original.version), false).is_err());
    assert!(card.check_text(&card.draft.text, false, &card.append_offsets, &card.history.uncertain).is_err());
    card.edit_draft("/project/src".into(), Some(&[crate::protocol::DraftEdit::Replace {
        start: 0, end: 13, insert: 0, group: 1, grouped: false,
    }]))?;
    assert!(card.check_text(&card.draft.text, false, &card.append_offsets, &card.history.uncertain).is_ok());
    Ok(())
}

#[test]
fn immediate_edit_is_bound_to_one_local_clear() -> Result<()> {
    use crate::protocol::DraftEdit;
    for order in ["edit", "clear", "external", "revoke", "invalid", "duplicate", "ime", "ime-first"] {
        let root = tempfile::tempdir()?;
        let (mut card, _) = ready_card(root.path())?;
        card.subscribe();
        card.append_offsets.push(2);
        card.edit_from_desktop(&card.draft.generation.clone(), card.draft.version, Some(9), false, "sent".into(), Some(&[]))?;
        let base = card.draft.clone();
        card.submit(base.text.clone(), None, SendIntent::NewTurn, true)?;
        let edit = |card: &mut ConversationCard| {
            let ops = [DraftEdit::Replace {
                start: 0, end: if order == "invalid" { 9 } else { 4 },
                insert: 4, group: 1, grouped: false,
            }];
            let ime = order.starts_with("ime");
            card.edit_from_desktop(&base.generation, base.version, Some(if order == "duplicate" { 9 } else { 10 }), ime,
                base.text.clone(), Some(if ime { &[] } else { &ops }))?;
            card.composing = ime;
            Ok::<_, ConversationFault>(())
        };
        let first = matches!(order, "edit" | "ime-first");
        if first {
            edit(&mut card)?;
        }
        let updates = poll_until(&mut card, |c| c.pending.is_none());
        assert_eq!(updates.iter().filter(|u| matches!(u, ConversationUpdate::Receipt(r) if r.accepted)).count(), 1);
        assert_eq!(updates.iter().any(|u| matches!(u, ConversationUpdate::Draft(_))), !first);
        if !first {
            assert!(card.draft.text.is_empty());
            match order {
                "external" => card.set_draft("outside".into()),
                "revoke" => card.composer.revoke(),
                _ => {}
            }
            if matches!(order, "external" | "revoke" | "invalid" | "duplicate") {
                assert!(edit(&mut card).is_err());
                assert_eq!(card.draft.text, if order == "external" { "outside" } else { "" });
                continue;
            }
            edit(&mut card)?;
        }
        assert_eq!(card.draft.text, "sent");
        assert_eq!(card.draft.version, base.version + if !first { 2 } else if order == "edit" { 1 } else { 0 });
        if order.starts_with("ime") {
            assert_eq!(card.append_offsets, [2]);
        } else {
            assert!(card.append_offsets.is_empty());
            assert!(edit(&mut card).is_err());
        }
    }
    Ok(())
}
