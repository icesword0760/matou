use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::Duration,
};

use super::{
    Adapter, AdapterError, ApprovalDecision, CommandDescriptor, ConversationEvent, EventEnvelope,
    EventMeta, ProviderId, QuestionAnswer, SendDestination, SendInput, SendIntent, SendReceipt,
    StartSpec, TurnEndReason,
};

#[derive(Debug, Default)]
pub struct FakeCalls {
    pub sent: Vec<SendInput>,
    pub approvals: Vec<(EventMeta, String, ApprovalDecision)>,
    pub questions: Vec<(EventMeta, String, Vec<QuestionAnswer>)>,
    pub question_cancellations: Vec<(EventMeta, String)>,
}

pub struct FakeAdapter {
    calls: Arc<Mutex<FakeCalls>>,
    script: Vec<ConversationEvent>,
    scripted_envelopes: Vec<EventEnvelope>,
    queued: VecDeque<EventEnvelope>,
    injected_tx: Sender<EventEnvelope>,
    injected_rx: Receiver<EventEnvelope>,
    identity: Option<EventMeta>,
    generation: u64,
    active_turn: Option<String>,
    next_turn: u64,
    initial_id: String,
    replay_on_resume: bool,
    resume_override: Option<String>,
    shutdown_delay: Duration,
    shutdown_failure: bool,
}

impl FakeAdapter {
    /// Applies the current run identity to the script on each start.
    pub fn scripted(events: Vec<ConversationEvent>) -> Self {
        let (injected_tx, injected_rx) = mpsc::channel();
        Self {
            calls: Arc::default(),
            script: events,
            scripted_envelopes: Vec::new(),
            queued: VecDeque::new(),
            injected_tx,
            injected_rx,
            identity: None,
            generation: 0,
            active_turn: None,
            next_turn: 0,
            initial_id: "session-a".into(),
            replay_on_resume: true,
            resume_override: None,
            shutdown_delay: Duration::ZERO,
            shutdown_failure: false,
        }
    }

    /// Replays explicitly tagged envelopes unchanged, including stale and duplicate events.
    pub fn with_events(events: Vec<EventEnvelope>) -> Self {
        Self {
            scripted_envelopes: events,
            ..Self::scripted(Vec::new())
        }
    }

    #[doc(hidden)]
    pub fn bound(provider: ProviderId, card_id: String, session_id: String) -> Self {
        let mut adapter = Self::scripted(Vec::new());
        adapter.begin(provider, card_id, session_id, false);
        adapter
    }

    pub(crate) fn initial_id(mut self, id: String) -> Self {
        self.initial_id = id;
        self.replay_on_resume = false;
        self
    }

    #[doc(hidden)]
    pub fn switch_fault(mut self, wrong_id: bool, shutdown_delay: Duration, shutdown_failure: bool) -> Self {
        self.resume_override = wrong_id.then(|| "different-session".to_owned());
        self.shutdown_delay = shutdown_delay;
        self.shutdown_failure = shutdown_failure;
        self
    }

    pub fn calls(&self) -> Arc<Mutex<FakeCalls>> {
        Arc::clone(&self.calls)
    }

    pub fn event_sender(&self) -> Sender<EventEnvelope> {
        self.injected_tx.clone()
    }

    fn begin(&mut self, provider: ProviderId, card_id: String, session_id: String, replay: bool) {
        self.identity = Some(EventMeta {
            provider,
            card_id,
            session_id,
            generation: self.generation,
            sequence: 0,
        });
        self.active_turn = None;
        self.next_turn = 0;
        self.queued.clear();
        self.emit(ConversationEvent::Ready);
        if replay {
            for event in self.script.clone() {
                self.emit(event);
            }
            self.queued.extend(self.scripted_envelopes.iter().cloned());
        }
    }

    fn emit(&mut self, event: ConversationEvent) {
        if let Some(next_meta) = self.identity.as_mut() {
            self.queued.push_back(EventEnvelope {
                meta: next_meta.clone(),
                event,
            });
            next_meta.sequence += 1;
        }
    }

    fn observe(&mut self, envelope: &EventEnvelope) {
        let Some(identity) = self.identity.as_mut() else {
            return;
        };
        let meta = &envelope.meta;
        if (
            meta.provider,
            &meta.card_id,
            &meta.session_id,
            meta.generation,
        ) != (
            identity.provider,
            &identity.card_id,
            &identity.session_id,
            identity.generation,
        ) {
            return;
        }
        identity.sequence = identity.sequence.max(meta.sequence.saturating_add(1));
        match &envelope.event {
            ConversationEvent::TurnStarted { turn_id } => self.active_turn = Some(turn_id.clone()),
            ConversationEvent::TurnEnded { turn_id, .. }
                if self.active_turn.as_ref() == Some(turn_id) =>
            {
                self.active_turn = None;
            }
            _ => {}
        }
    }
}

impl Adapter for FakeAdapter {
    fn set_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError> {
        let session_id = self.initial_id.clone();
        self.generation = spec.generation;
        self.begin(spec.provider, spec.card_id, session_id.clone(), true);
        Ok(session_id)
    }

    fn resume(&mut self, session_id: String) -> Result<String, AdapterError> {
        let session_id = self.resume_override.clone().unwrap_or(session_id);
        let identity = self.identity.as_ref().ok_or_else(|| AdapterError {
            code: "fake_unbound".into(),
            message: "start the fake before resuming a session".into(),
            retryable: false,
        })?;
        self.begin(
            identity.provider,
            identity.card_id.clone(),
            session_id.clone(),
            self.replay_on_resume,
        );
        Ok(session_id)
    }

    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError> {
        let intent = input.intent;
        self.calls.lock().unwrap().sent.push(input);
        let (accepted, destination) = match intent {
            SendIntent::NewTurn => {
                let accepted = self.active_turn.is_none();
                if accepted {
                    self.next_turn += 1;
                    let turn_id = format!("turn-{}", self.next_turn);
                    self.active_turn = Some(turn_id.clone());
                    self.emit(ConversationEvent::TurnStarted { turn_id });
                }
                (accepted, SendDestination::NewTurn)
            }
            SendIntent::SteerCurrent => (self.active_turn.is_some(), SendDestination::CurrentTurn),
            SendIntent::QueueNext => (true, SendDestination::NextTurn),
        };
        Ok(SendReceipt {
            accepted,
            destination,
        })
    }

    fn answer_approval(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), AdapterError> {
        self.calls
            .lock()
            .unwrap()
            .approvals
            .push((meta.clone(), request_id.into(), decision));
        Ok(())
    }

    fn answer_question(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        self.calls
            .lock()
            .unwrap()
            .questions
            .push((meta.clone(), request_id.into(), answers));
        Ok(())
    }

    fn cancel_question(&mut self, meta: &EventMeta, request_id: &str) -> Result<(), AdapterError> {
        self.calls
            .lock()
            .unwrap()
            .question_cancellations
            .push((meta.clone(), request_id.into()));
        Ok(())
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        if let Some(turn_id) = self.active_turn.take() {
            self.emit(ConversationEvent::TurnEnded {
                turn_id,
                reason: TurnEndReason::Interrupted,
            });
        }
        Ok(())
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        Vec::new()
    }

    fn set_model(&mut self, _: &str) -> Result<(), AdapterError> {
        Ok(())
    }

    fn set_permission_mode(&mut self, _: &str) -> Result<(), AdapterError> {
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        if !self.shutdown_delay.is_zero() {
            std::thread::sleep(std::mem::take(&mut self.shutdown_delay));
        }
        if self.shutdown_failure {
            return Err(AdapterError {
                code: "fake_stop_unconfirmed".into(),
                message: "The fake adapter withheld its shutdown acknowledgement".into(),
                retryable: true,
            });
        }
        self.active_turn = None;
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError> {
        let mut events: Vec<_> = self.queued.drain(..).collect();
        if events.is_empty() && !timeout.is_zero() {
            events.extend(self.injected_rx.recv_timeout(timeout));
        }
        // Take the current batch without chasing a producer that keeps writing.
        events.extend(self.injected_rx.try_iter().take(256));
        for event in &events {
            self.observe(event);
        }
        Ok(events)
    }
}

#[cfg(feature = "conversation-fake")]
#[doc(hidden)]
pub mod controller_contract {
    pub use super::super::controller::tests::{
        approval_checks_generation_and_full_identity_before_delivering_once,
        mode_selection_is_locked_while_the_engine_is_live,
        poll_deduplicates_source_sequences_without_losing_out_of_order_items,
        question_answers_are_delivered_only_to_the_matching_request,
        ready_binds_to_the_card_and_send_forwards_the_complete_input,
        stop_expires_pending_approval_before_the_adapter_can_be_interrupted,
    };
}
