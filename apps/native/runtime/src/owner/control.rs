//! Trusted runtime entry points. No serialized worker facts are accepted from UI.
#![allow(dead_code)] // wired by the shared protocol integration
use super::*;
use conversation::composer::{
    control::*,
    handoff::{self, Confirmation, Evidence, HandoffSnapshot, Identity, LaunchGuarantees},
    operation::{
        Event, ExpectedEvidence, Operation, OperationFact, Progress, Registration, Request,
    },
};

const UNSUPPORTED: ConversationFault = ConversationFault(
    "CONTROL_UNAVAILABLE",
    "This worker cannot bind the requested turn",
);
const CONFLICT: ConversationFault =
    ConversationFault("CONTROL_CONFLICT", "This operation ID is already in use");

#[derive(Default)]
pub(super) struct Ledger {
    activity: Option<HandoffSnapshot>,
    // Invalidating a cached snapshot must not make a delayed nonce fresh.
    watermark: Option<(u64, u64)>,
    last_switch: Option<(u64, u64)>,
    // Operation owns its private comparison snapshot. Keep recovery text out
    // of the UI state and return it only on an explicit, scoped lookup.
    recoverable: HashMap<String, ConversationDraft>,
    retained: Vec<String>,
    completed: Vec<Step>,
    operations: HashMap<String, Operation>,
    rows: VecDeque<Outcome>,
}
impl Ledger {
    pub(super) fn invalidate(&mut self) {
        self.activity = None;
    }
    // Expected steps carry the frozen nonce and are recorded only through
    // ControlSwitch::record. A newer external snapshot always wins, even ABA.
    fn current<'a>(&'a self, switch: &'a ControlSwitch) -> Option<&'a HandoffSnapshot> {
        let latest = self.activity.as_ref()?;
        let frozen = switch.activity();
        Some(
            if latest.generation == frozen.generation && latest.nonce == frozen.nonce {
                frozen
            } else {
                latest
            },
        )
    }
    fn stale(&self, s: &HandoffSnapshot) -> bool {
        self.watermark
            .is_some_and(|(generation, nonce)| generation == s.generation && nonce >= s.nonce)
    }
    fn remember(&mut self, s: HandoffSnapshot) {
        self.watermark = Some((s.generation, s.nonce));
        self.activity = Some(s);
    }
    fn observe(
        &mut self,
        id: &str,
        event: Event<'_>,
    ) -> Result<Option<Progress>, ConversationFault> {
        let row = self
            .rows
            .iter_mut()
            .find(|r| r.action.id() == id)
            .ok_or(ConversationFault::STALE)?;
        let ControlAction::Submit { generation, .. } = &row.action else {
            return Err(CONFLICT);
        };
        let op = self
            .operations
            .get_mut(id)
            .ok_or(ConversationFault::STALE)?;
        let progress = op.observe(&OperationFact {
            op_id: id,
            scope_id: generation,
            action: "new_turn",
            native_id: None,
            event,
        });
        if progress == row.progress {
            return Ok(None);
        }
        row.progress = progress;
        row.destination = matches!(progress, Progress::Accepted | Progress::Applied)
            .then_some(SendDestination::NewTurn);
        if progress == Progress::Applied {
            self.recoverable.remove(id);
        }
        Ok(Some(progress))
    }
    fn register(
        &mut self,
        action: ControlAction,
        draft: &ConversationDraft,
    ) -> Result<(), ConversationFault> {
        let request = Request {
            op_id: action.id().into(),
            scope_id: draft.generation.clone(),
            action: "new_turn".into(),
            target: "new_turn".into(),
            expected: ExpectedEvidence::AuthoritativeReadback,
            consume: Some(0..draft.text.len()),
        };
        if Operation::register(&mut self.operations, request, draft) != Registration::New {
            return Err(CONFLICT);
        }
        // Bound completed snapshots. Pending and uncertain deliveries are never evicted.
        if self.rows.len() >= 64
            && let Some(index) = self
                .rows
                .iter()
                .position(|r| matches!(r.progress, Progress::Applied | Progress::Rejected))
        {
            let old = self.rows.remove(index).unwrap();
            self.operations.remove(old.action.id());
            self.recoverable.remove(old.action.id());
        }
        self.recoverable.insert(action.id().into(), draft.clone());
        self.rows.push_back(Outcome {
            action,
            progress: Progress::Registered,
            destination: None,
        });
        Ok(())
    }
}
impl ConversationCard {
    // Both SubmitDraft and the explicit control entry send the current draft.
    // Worker idleness only ends the turn, not an unresolved delivery.
    pub(super) fn validate_draft_send(&self) -> Result<(), ConversationFault> {
        if self.materials.occupied() || self.draft.view.choice.is_some() {return Err(ConversationFault::BUSY);}
        self.validate_delivery()
    }
    pub(super) fn has_unresolved_submit(&self) -> bool {
        self.controls.rows.iter().any(|row| {
            matches!(
                row.progress,
                Progress::Registered | Progress::Accepted | Progress::Unknown
            ) && matches!(&row.action, ControlAction::Submit { generation, version, .. }
                    if generation == &self.draft.generation && *version == self.draft.version)
        })
    }

    pub(super) fn validate_delivery(&self) -> Result<(), ConversationFault> {
        self.validate_send()?;
        if self.has_unresolved_submit() {
            return Err(ConversationFault(
                "CONTROL_DELIVERY_PENDING",
                "Check the previous delivery before sending this draft again",
            ));
        }
        Ok(())
    }

    fn check_delivery(
        &self,
        id: &str,
        session: &str,
        generation: u64,
        op_id: &str,
    ) -> Result<(), ConversationFault> {
        let belongs = self.controls.rows.iter().any(|row| match &row.action {
            ControlAction::Submit {
                generation,
                op_id: key,
                ..
            } => generation == &self.draft.generation && key == op_id,
            _ => false,
        });
        if !belongs
            || !self.ready_identity_matches(id, Some(session))
            || self.worker_generation != generation
        {
            return Err(ConversationFault::STALE);
        }
        Ok(())
    }
    fn check_source(&self, id: &str, s: &HandoffSnapshot) -> Result<(), ConversationFault> {
        if s.card != id
            || !s.verified
            || s.generation != self.worker_generation
            || !matches!(&s.identity, Identity::ResumeExpected(session)
                if self.ready_identity_matches(id, Some(session)))
        {
            return Err(ConversationFault::STALE);
        }
        Ok(())
    }
    fn check_snapshot(&self, id: &str, s: &HandoffSnapshot) -> Result<(), ConversationFault> {
        self.check_source(id, s)?;
        self.check_activity(s)
    }
    fn check_activity(&self, s: &HandoffSnapshot) -> Result<(), ConversationFault> {
        if s.draft != format!("{}:{}", self.draft.generation, self.draft.version) {
            return Err(ConversationFault::STALE);
        }
        let EngineState::Ready {
            root_running,
            waiting,
            background_tasks,
            ..
        } = self.state
        else {
            return Err(ConversationFault::NOT_READY);
        };
        if root_running != matches!(s.turn, Evidence::Known(Some(_)))
            || waiting != matches!(&s.pending,Evidence::Known(ids) if !ids.is_empty())
            || background_tasks
                != match &s.background {
                    Evidence::Known(ids) => ids.len(),
                    _ => 0,
                }
        {
            return Err(ConversationFault::BUSY);
        }
        Ok(())
    }
    pub(super) fn finish_control(
        &mut self,
        id: &str,
        result: &Result<SendReceipt, ControllerError>,
        updates: &mut Vec<ConversationUpdate>,
    ) {
        let event = match result {
            Ok(r) if r.accepted && r.destination == SendDestination::NewTurn => Event::Accepted,
            Err(
                ControllerError::StaleGeneration
                | ControllerError::NotReady(_)
                | ControllerError::WrongIdentity,
            ) => Event::Rejected,
            _ => Event::Disconnected,
        };
        if let Err(fault) = self.settle_control(id, event, updates) {
            updates.push(fault.update());
        }
    }

    // A worker acknowledgement proves admission only. The legacy ordinary
    // send path keeps its accepted semantics; this path requires readback.
    fn settle_control(
        &mut self,
        id: &str,
        event: Event<'_>,
        updates: &mut Vec<ConversationUpdate>,
    ) -> Result<(), ConversationFault> {
        let Some(progress) = self.controls.observe(id, event)? else {
            return Ok(());
        };
        match progress {
            Progress::Applied => {
                if self.controls.operations[id].can_consume(&self.draft) {
                    self.set_draft(String::new());
                    updates.push(ConversationUpdate::Draft(self.draft.clone()));
                }
            }
            Progress::Accepted => updates.push(ConversationUpdate::Receipt(SendReceipt {
                accepted: true,
                destination: SendDestination::NewTurn,
            })),
            Progress::Rejected => {
                updates.push(ConversationFault("CONTROL_NOT_SENT", "Message was not sent").update())
            }
            Progress::Unknown => updates.push(
                ConversationFault("CONTROL_UNCONFIRMED", "Delivery could not be confirmed")
                    .update(),
            ),
            _ => {}
        }
        Ok(())
    }
}

impl ShellOwner {
    pub(super) fn conversation_handoff_blocks(&self, id: &str) -> bool {
        self.mode_switches.contains_key(id)
            || self.control_switches.contains_key(id)
            || self.switch_blocked.contains(id)
    }

    fn control_guard(&self, id: &str) -> Result<&ConversationCard, ConversationFault> {
        if self.conversation_handoff_blocks(id) {
            return Err(ConversationFault::SWITCHING);
        }
        let card = self
            .conversation_cards
            .get(id)
            .ok_or(ConversationFault::NOT_READY)?;
        if self.control_is_read_only().unwrap_or(true)
            || !self.conversation_modes.contains(id)
            || self.has_shell_worker(id)
            || card.worker_failed
            || card.identity.as_deref().is_none_or(|s| s.trim().is_empty())
            || !card.ready_identity_matches(id, card.resume_expected.as_deref())
        {
            return Err(ConversationFault::NOT_READY);
        }
        match card.state {
            EngineState::Ready { waiting: false, .. } => Ok(card),
            state => Err(ConversationFault::state(state).unwrap_or(ConversationFault::NOT_READY)),
        }
    }
    pub(crate) fn conversation_control_state(&self, id: &str) -> Option<ControlState> {
        let switch = self.control_switches.get(id);
        let card = self.conversation_cards.get(id);
        let activity = match (card, switch) {
            (Some(c), Some(sw)) => c.controls.current(sw).cloned(),
            (Some(c), None) => c.controls.activity.clone(),
            (None, Some(sw)) => Some(sw.activity().clone()),
            _ => None,
        };
        Some(ControlState {
            generation: match card {
                Some(c) => c.worker_generation,
                None => activity.as_ref()?.generation,
            },
            activity,
            capabilities: Capabilities::default(),
            blocked: self
                .control_guard(id)
                .and_then(ConversationCard::validate_draft_send)
                .err(),
            frozen: switch.is_some() || self.mode_switches.contains_key(id),
            operations: card
                .map(|c| c.controls.rows.iter().cloned().collect())
                .unwrap_or_default(),
            retained: card
                .into_iter()
                .flat_map(|c| c.controls.retained.iter().cloned())
                .chain(
                    switch
                        .into_iter()
                        .flat_map(|s| s.retained().into_iter().map(String::from)),
                )
                .collect(),
            completed: switch
                .map(|s| s.completed().to_vec())
                .or_else(|| card.map(|c| c.controls.completed.clone()))
                .unwrap_or_default(),
        })
    }
    pub(crate) fn conversation_control(
        &mut self,
        id: &str,
        action: ControlAction,
    ) -> Result<ControlState, ConversationFault> {
        let card = self.control_guard(id)?;
        if let Some(row) = card
            .controls
            .rows
            .iter()
            .find(|r| r.action.id() == action.id())
        {
            if row.action != action {
                return Err(CONFLICT);
            }
            return self
                .conversation_control_state(id)
                .ok_or(ConversationFault::STALE);
        }
        if card.controls.activity.as_ref().is_some_and(|s| {
            matches!(s.turn, Evidence::Unknown) || matches!(s.pending, Evidence::Unknown)
        }) {
            return Err(ConversationFault::NOT_READY);
        }
        let turn = match card.controls.activity.as_ref().map(|s| &s.turn) {
            Some(Evidence::Known(Some(t))) => Some(t.as_str()),
            _ => None,
        };
        let ControlAction::Submit {
            generation,
            version,
            ..
        } = &action
        else {
            let ControlAction::Stop {
                generation,
                expected_turn,
                ..
            } = &action
            else {
                unreachable!()
            };
            if *generation != card.worker_generation || turn != Some(expected_turn.as_str()) {
                return Err(ConversationFault::STALE);
            }
            // WorkerCommand::Stop shuts down the engine and cannot bind a turn.
            return Err(UNSUPPORTED);
        };
        card.validate_draft(Some(generation), Some(*version), false)?;
        card.validate_draft_send()?;
        let Some(Dispatch::Send(intent @ SendIntent::NewTurn)) =
            Capabilities::default().route(&action, card.worker_generation, turn)
        else {
            return Err(UNSUPPORTED);
        };
        if let Some(fault) = ConversationFault::state(card.state) {
            return Err(fault);
        }
        card.check_text(
            &card.draft.text,
            false,
            &card.append_offsets,
            &card.history.uncertain,
        )?;
        let card = self.conversation_cards.get_mut(id).unwrap();
        let op = action.id().to_owned();
        card.controls.register(action, &card.draft)?;
        if let Err(fault) = card.submit(card.draft.text.clone(), None, intent, true) {
            card.controls.observe(&op, Event::Rejected)?;
            return Err(fault);
        }
        card.pending.as_mut().unwrap().control_id = Some(op);
        self.conversation_control_state(id)
            .ok_or(ConversationFault::STALE)
    }
    pub(crate) fn rejected_control_draft(
        &self,
        id: &str,
        op_id: &str,
    ) -> Option<&ConversationDraft> {
        let card = self.conversation_cards.get(id)?;
        let ledger = &card.controls;
        let draft = ledger.recoverable.get(op_id)?;
        (draft.generation == card.draft.generation
            && ledger
                .rows
                .iter()
                .any(|row| row.action.id() == op_id && row.progress == Progress::Rejected))
        .then_some(draft)
    }

    pub(crate) fn observe_control(
        &mut self,
        id: &str,
        fact: ControlFact,
    ) -> Result<(), ConversationFault> {
        let card = self
            .conversation_cards
            .get_mut(id)
            .ok_or(ConversationFault::NOT_READY)?;
        let mut updates = Vec::new();
        match fact {
            ControlFact::Activity(s) => {
                if card.controls.stale(&s) {
                    return Err(ConversationFault::STALE);
                }
                // Source identity is authoritative even if the corresponding
                // state event has not arrived. Revoke first, never use the old
                // snapshot while waiting for a consistent newer readback.
                card.check_source(id, &s)?;
                if card.controls.activity.as_ref().is_some_and(|old|
                    old.route != s.route || old.permissions != s.permissions
                    || old.model != s.model || old.tier != s.tier)
                {
                    card.materials.revoke();
                }
                card.controls.watermark = Some((s.generation, s.nonce));
                card.controls.invalidate();
                if let Some(switch) = self.control_switches.get_mut(id) {
                    switch.abort();
                }
                card.check_activity(&s)?;
                card.controls.activity = Some(s);
            }
            ControlFact::Delivery {
                session,
                generation,
                op_id,
                destination,
                accepted,
            } => {
                card.check_delivery(id, &session, generation, &op_id)?;
                let event = if accepted && destination == SendDestination::NewTurn {
                    Event::Accepted
                } else {
                    Event::Timeout
                };
                card.settle_control(&op_id, event, &mut updates)?;
            }
            ControlFact::CheckedDelivery {
                session,
                generation,
                op_id,
                delivered,
            } => {
                card.check_delivery(id, &session, generation, &op_id)?;
                let event = if delivered {
                    Event::Readback("new_turn")
                } else {
                    Event::Rejected
                };
                card.settle_control(&op_id, event, &mut updates)?;
            }
        }
        self.pending.extend(
            updates
                .into_iter()
                .map(|update| conversation_update(id, update)),
        );
        Ok(())
    }
    // Called only by the existing switch coordinator, with a fresh trusted
    // snapshot. The coordinator owns persistence of independently retained drafts.
    pub(crate) fn control_switch_mut(
        &mut self,
        id: &str,
        nonce: u64,
    ) -> Option<&mut ControlSwitch> {
        let switch = self.control_switches.get_mut(id)?;
        if switch.activity().nonce != nonce {
            return None;
        }
        if !switch.released() {
            let card = self.conversation_cards.get(id)?;
            if card.controls.current(switch) != Some(switch.activity()) {
                switch.abort();
                return None;
            }
        }
        Some(switch)
    }
    pub(crate) fn cancel_control_switch(
        &mut self,
        id: &str,
        source: &HandoffSnapshot,
    ) -> Result<(), ConversationFault> {
        let switch = self
            .control_switches
            .get(id)
            .ok_or(ConversationFault::STALE)?;
        if switch.released() {
            return Err(ConversationFault::SWITCHING);
        }
        let card = self
            .conversation_cards
            .get_mut(id)
            .ok_or(ConversationFault::NOT_READY)?;
        if card.controls.current(switch) != Some(source) {
            return Err(ConversationFault::STALE);
        }
        card.check_snapshot(id, source)?;
        card.controls
            .retained
            .extend(switch.retained().into_iter().map(String::from));
        card.controls.completed = switch.completed().to_vec();
        card.controls.remember(source.clone());
        self.control_switches.remove(id);
        Ok(())
    }
    pub(crate) fn finish_control_switch(
        &mut self,
        id: &str,
        observed: &HandoffSnapshot,
        accepted: Option<&HandoffSnapshot>,
    ) -> handoff::Gate {
        let Some(switch) = self.control_switches.get(id) else {
            return handoff::Gate::Block;
        };
        let gate = switch.admit(observed, accepted);
        if gate == handoff::Gate::Allow {
            self.control_switches.remove(id);
        }
        gate
    }
    pub(crate) fn begin_control_switch(
        &mut self,
        id: &str,
        source: &HandoffSnapshot,
        target: &LaunchGuarantees,
        confirmation: Option<Confirmation>,
    ) -> Result<(), ConversationFault> {
        let card = self.control_guard(id)?;
        card.validate_send()?;
        if card.materials.occupied() {
            return Err(ConversationFault::BUSY);
        }
        card.check_snapshot(id, source)?;
        if card.controls.last_switch == Some((source.generation, source.nonce))
            || (card.controls.stale(source) && card.controls.activity.as_ref() != Some(source))
            || card.controls.rows.iter().any(|r| {
                matches!(
                    r.progress,
                    Progress::Registered | Progress::Accepted | Progress::Unknown
                )
            })
        {
            return Err(ConversationFault::BUSY);
        }
        let switch = ControlSwitch::begin(source, target, confirmation)
            .ok_or(ConversationFault::SWITCHING)?;
        let ledger = &mut self
            .conversation_cards
            .get_mut(id)
            .ok_or(ConversationFault::NOT_READY)?
            .controls;
        ledger.remember(source.clone());
        ledger.last_switch = Some((source.generation, source.nonce));
        self.control_switches.insert(id.into(), switch);
        Ok(())
    }
}
