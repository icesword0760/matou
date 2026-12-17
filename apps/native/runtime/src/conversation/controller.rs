use std::{
    collections::HashSet,
    fmt,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use super::{
    Adapter, AdapterError, ApprovalDecision, ConversationEvent, EngineState, EngineStateMachine,
    EngineTransition, EventEnvelope, EventMeta, PendingRequest, ProviderId, QuestionAnswer,
    RequestError, RequestKind, RequestRegistry, RequestState, SendInput, SendReceipt, StartSpec,
    TransitionError,
};

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SwitchTarget {
    Terminal,
    Conversation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControllerError {
    WorkerGone,
    CardAlreadyOwned,
    WorkerStartFailed(String),
    StaleGeneration,
    WrongIdentity,
    WrongRequestKind,
    NotReady(EngineState),
    UnsupportedMode(SwitchTarget),
    Adapter(AdapterError),
    Request(RequestError),
    Transition(TransitionError),
}

impl fmt::Display for ControllerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WorkerGone => f.write_str("the conversation worker has exited"),
            Self::CardAlreadyOwned => f.write_str("the card already has a conversation worker"),
            Self::WorkerStartFailed(error) => write!(f, "could not start worker: {error}"),
            Self::StaleGeneration => f.write_str("the request belongs to a previous run"),
            Self::WrongIdentity => f.write_str("the command targets a different card or session"),
            Self::WrongRequestKind => f.write_str("the answer does not match the request kind"),
            Self::NotReady(state) => write!(f, "the engine is {state:?}"),
            Self::UnsupportedMode(target) => write!(f, "{target:?} cannot start this engine"),
            Self::Adapter(error) => error.fmt(f),
            Self::Request(error) => write!(f, "request rejected: {error:?}"),
            Self::Transition(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ControllerError {}

impl From<AdapterError> for ControllerError {
    fn from(error: AdapterError) -> Self {
        Self::Adapter(error)
    }
}

impl From<RequestError> for ControllerError {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::StaleGeneration => Self::StaleGeneration,
            _ => Self::Request(error),
        }
    }
}

impl From<TransitionError> for ControllerError {
    fn from(error: TransitionError) -> Self {
        Self::Transition(error)
    }
}

/// Only the conversation worker can access the controller in a production build.
pub(super) struct SessionController {
    card_id: String,
    provider: ProviderId,
    adapter: Option<Box<dyn Adapter>>,
    requests: RequestRegistry,
    engine: EngineStateMachine,
    session_id: Option<String>,
    start_attempted: bool,
    mode: SwitchTarget,
    seen: HashSet<(u64, u64)>,
    root_turn: Option<String>,
    background_tasks: HashSet<String>,
}

impl SessionController {
    pub(super) fn new(card_id: String, provider: ProviderId, adapter: Box<dyn Adapter>) -> Self {
        Self {
            card_id,
            provider,
            adapter: Some(adapter),
            requests: RequestRegistry::default(),
            engine: EngineStateMachine::new(),
            session_id: None,
            start_attempted: false,
            mode: SwitchTarget::Conversation,
            seen: HashSet::new(),
            root_turn: None,
            background_tasks: HashSet::new(),
        }
    }

    pub(super) fn state(&self) -> &EngineState {
        self.engine.state()
    }

    pub(super) fn provider(&self) -> ProviderId {
        self.provider
    }

    pub(super) fn generation(&self) -> u64 {
        self.engine.generation()
    }

    pub(super) fn start(&mut self, spec: StartSpec) -> Result<(), ControllerError> {
        self.open(spec, None)
    }

    pub(super) fn resume(&mut self, spec: StartSpec, id: String) -> Result<(), ControllerError> {
        self.open(spec, Some(id))
    }

    fn open(&mut self, mut spec: StartSpec, resume: Option<String>) -> Result<(), ControllerError> {
        if spec.provider != self.provider || spec.card_id != self.card_id {
            return Err(ControllerError::WrongIdentity);
        }
        if self.mode != SwitchTarget::Conversation {
            return Err(ControllerError::UnsupportedMode(self.mode));
        }
        if !self.can_start() {
            return Err(ControllerError::NotReady(*self.state()));
        }

        // Even a newly spawned worker for the same card must reject old buttons.
        let generation = NEXT_GENERATION
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |generation| {
                generation.checked_add(1)
            })
            .expect("generation exhausted");
        self.engine.begin_run(generation);
        self.seen.clear();
        self.root_turn = None;
        self.background_tasks.clear();
        self.session_id = None;
        self.start_attempted = true;
        spec.generation = generation;
        let adapter = self
            .adapter
            .as_mut()
            .expect("starting engine owns its adapter");
        adapter.set_generation(generation);
        let id = match resume {
            Some(expected) => {
                let actual = adapter.resume(expected.clone())?;
                if actual != expected {
                    return Err(ControllerError::WrongIdentity);
                }
                actual
            }
            None => adapter.start(spec)?,
        };
        self.session_id = Some(id);
        Ok(())
    }

    pub(super) fn mcp_inventory(&mut self) -> Option<Vec<crate::protocol::McpServer>> {
        if !matches!(
            self.state(),
            EngineState::Ready {
                idle: true,
                waiting: false,
                ..
            }
        ) {
            return None;
        }
        self.adapter.as_mut()?.mcp_inventory()
    }

    pub(super) fn skill_text(&mut self, skill:Option<(String,String)>)->Option<String> {
        if !matches!(self.state(),EngineState::Ready{idle:true,waiting:false,..}) {return None;}
        let adapter=self.adapter.as_mut()?;
        match skill {
            None=>adapter.reload_skills().then(String::new),
            Some((name,ticket))=>adapter.skill_text(&name,&ticket)
                .filter(|s|!s.trim().is_empty() && s.len()<=64*1024 && !s.contains('\0')),
        }
    }

    pub(super) fn discovery(
        &mut self,
        retry: bool,
    ) -> Option<std::sync::Arc<crate::protocol::Discovery>> {
        if !matches!(self.state(), EngineState::Ready { .. }) {
            return None;
        }
        self.adapter.as_mut()?.discovery(retry)
    }

    pub(super) fn model_read_pending(&self) -> bool {
        self.adapter
            .as_ref()
            .is_some_and(|a| a.model_read_pending())
    }

    pub(super) fn refresh_models(&mut self, generation: u64) {
        if generation == self.generation()
            && matches!(self.provider, ProviderId::Claude | ProviderId::Codex | ProviderId::Dsh)
            && matches!(
                self.state(),
                EngineState::Ready {
                    waiting: false,
                    root_running: false,
                    ..
                }
            )
            && self.pending_requests().is_empty()
            && let Some(adapter) = self.adapter.as_mut()
        {
            let _ = adapter.request_model_options();
        }
    }
    pub(super) fn path_probe_busy(&self) -> bool {
        self.can_poll()
            && (!matches!(
                self.state(),
                EngineState::Ready {
                    idle: true,
                    waiting: false,
                    root_running: false,
                    background_tasks: 0
                }
            ) || !self.pending_requests().is_empty())
    }

    pub(super) fn path_destination(
        &mut self,
        generation: u64,
        scope: &str,
    ) -> Option<super::codex::PathDestination> {
        if self.provider != ProviderId::Codex
            || generation != self.generation()
            || self.path_probe_busy()
            || self.material_scope().as_deref() != Some(scope)
        {
            return None;
        }
        self.adapter.as_mut()?.path_destination()
    }

    pub(super) fn workspace_input(&self) -> Option<super::WorkspaceInput> {
        let destination = self.adapter.as_ref()?.workspace_input()?;
        (!destination.session.trim().is_empty()
            && !destination.label.trim().is_empty()
            && destination.label.len() <= 128
            && !destination.label.chars().any(char::is_control))
            .then_some(destination)
    }
    pub(super) fn supports_compact(&self) -> bool {
        self.adapter.as_ref().is_some_and(|a| a.supports_compact())
    }
    pub(super) fn supports_steer(&self) -> bool {
        self.adapter.as_ref().is_some_and(|a| a.supports_steer())
    }
    pub(super) fn feedback_ready(&self) -> bool {
        self.adapter.as_ref().is_some_and(|a| a.feedback_ready())
    }
    pub(super) fn review_ready(&self) -> bool {
        self.adapter.as_ref().is_some_and(|a| a.review_ready())
    }
    pub(super) fn codex_profiles(&self) -> &[crate::protocol::CodexProfile] {
        self.adapter.as_ref().map_or(&[], |a| a.codex_profiles())
    }

    pub(super) fn codex_plan_change(&self) -> bool {
        self.adapter.as_ref().is_some_and(|a| a.codex_plan_change())
    }
    pub(super) fn codex_goal(&self) -> Option<&crate::protocol::GoalView> {
        self.adapter.as_ref()?.codex_goal()
    }
    pub(super) fn material_scope(&self) -> Option<String> {
        let adapter = self.adapter.as_ref()?;
        if !matches!(self.state(), EngineState::Ready { .. }) || !adapter.supports_materials() {
            return None;
        }
        let scope = adapter.material_scope();
        (!scope.is_empty()).then_some(scope)
    }
    pub(super) fn permission_source(&self) -> Option<String> {
        if self.provider() != ProviderId::Antigravity {
            return None;
        }
        // ACP's session revision is independent of image support.
        let source = self.adapter.as_ref()?.material_scope();
        (!source.is_empty()).then_some(source)
    }
    pub(super) fn speed_options(&self) -> Option<crate::protocol::ModelOptions> {
        self.adapter.as_ref()?.speed_options()
    }
    pub(super) fn reasoning_options(&self) -> Option<crate::protocol::ModelOptions> {
        self.adapter.as_ref()?.reasoning_options()
    }
    pub(super) fn material_result(
        &self,
        op: &super::CheckedOperation,
    ) -> Option<crate::protocol::OperationOutcome> {
        if !self.matches_identity(op.meta()) || !matches!(self.state(), EngineState::Ready { .. }) {
            return Some(crate::protocol::OperationOutcome::Unknown);
        }
        self.adapter.as_ref()?.material_result(op)
    }
    pub(super) fn interrupt_material(
        &mut self,
        meta: &EventMeta,
        turn: &str,
    ) -> crate::protocol::OperationOutcome {
        use crate::protocol::OperationOutcome::*;
        if self.provider != ProviderId::Antigravity
            || !self.matches_identity(meta)
            || self.root_turn.as_deref() != Some(turn)
            || !self.pending_requests().is_empty()
        {
            return Rejected;
        }
        match self.adapter.as_mut().map(|a| a.interrupt()) {
            Some(Ok(())) => Accepted,
            _ => Unknown,
        }
    }
    pub(super) fn preflight_detach(&mut self, generation: u64) -> Option<super::restore::RestoreFacts> {
        if generation != self.generation() || !matches!(self.state(), EngineState::Ready {
            idle: true, root_running: false, waiting: false, background_tasks: 0,
        }) { return None; }
        let activity = self.switch_activity();
        if activity.pending || activity.running { return None; }
        self.adapter.as_mut()?.preflight_detach()
    }

    pub(super) fn codex_rollout(&self) -> Option<std::path::PathBuf> {
        self.adapter.as_ref()?.codex_rollout().map(std::path::Path::to_path_buf)
    }

    pub(super) fn restore_facts(&self) -> Option<super::restore::RestoreFacts> {
        self.adapter.as_ref()?.restore_facts()
    }

    pub(super) fn permission_fact(&self) -> Option<(u64, crate::protocol::PermissionFact)> {
        if !matches!(self.state(), EngineState::Ready { .. }) {
            return None;
        }
        Some((self.generation(), self.adapter.as_ref()?.permission_fact()?))
    }

    pub(super) fn model_options(&self) -> Option<crate::protocol::ModelOptions> {
        let EngineState::Ready { waiting, root_running, .. } = *self.state() else {
            return None;
        };
        if !matches!(self.provider, ProviderId::Codex | ProviderId::Claude)
            && (waiting || root_running)
        {
            return None;
        }
        self.adapter.as_ref()?.model_options()
    }
    pub(super) fn model_result(
        &self,
        op: &super::CheckedOperation,
    ) -> Option<crate::protocol::OperationOutcome> {
        if !self.matches_identity(op.meta()) || self.adapter.is_none() {
            return Some(crate::protocol::OperationOutcome::Unknown);
        }
        self.adapter.as_ref()?.model_result(op)
    }
    pub(super) fn take_message_images(&mut self, event: &EventEnvelope) -> Option<crate::protocol::SentImages> {
        if !self.matches_identity(&event.meta) { return None }
        self.adapter.as_mut()?.take_message_images(event)
    }

    pub(super) fn execute_checked(
        &mut self,
        op: &super::CheckedOperation,
    ) -> Result<super::DispatchAck, ControllerError> {
        if !self.matches_identity(op.meta()) {
            return Err(ControllerError::WrongIdentity);
        }
        let busy = if let super::CheckedAction::Turn { turn, .. } = op.action() {
            if self.root_turn.as_ref() != Some(turn) {
                return Err(ControllerError::WrongIdentity);
            }
            true
        } else { false };
        if !matches!(self.state(), EngineState::Ready{waiting:false,root_running,..} if *root_running==busy || op.pauses_goal())
            || !self.pending_requests().is_empty()
        {
            return Err(ControllerError::NotReady(*self.state()));
        }
        Ok(self
            .adapter
            .as_mut()
            .ok_or(ControllerError::WorkerGone)?
            .execute_checked(op)?)
    }

    pub(super) fn send(&mut self, input: SendInput) -> Result<SendReceipt, ControllerError> {
        if !matches!(self.state(), EngineState::Ready { .. }) {
            return Err(ControllerError::NotReady(*self.state()));
        }
        let adapter = self
            .adapter
            .as_mut()
            .expect("ready engine owns its adapter");
        Ok(adapter.send(input)?)
    }

    pub(super) fn answer_approval(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ControllerError> {
        self.answer(meta, request_id, true, false, |adapter| {
            adapter.answer_approval(meta, request_id, decision)
        })
    }

    pub(super) fn answer_question(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), ControllerError> {
        self.answer(meta, request_id, false, false, |adapter| {
            adapter.answer_question(meta, request_id, answers)
        })
    }

    pub(super) fn cancel_question(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
    ) -> Result<(), ControllerError> {
        self.answer(meta, request_id, false, true, |adapter| {
            adapter.cancel_question(meta, request_id)
        })
    }

    pub(super) fn switch_activity(&self) -> super::switching::SwitchActivity {
        let mut pending: Vec<_> = self
            .pending_requests()
            .into_iter()
            .map(|(request, meta)| (request, meta.sequence))
            .collect();
        pending.sort_unstable();
        let mut tasks: Vec<_> = self.background_tasks.iter().collect();
        tasks.sort_unstable();
        super::switching::SwitchActivity {
            generation: format!(
                "{:?}",
                (self.generation(), &self.root_turn, tasks, &pending)
            ),
            pending: !pending.is_empty(),
            running: self.root_turn.is_some() || !self.background_tasks.is_empty(),
        }
    }

    pub(super) fn accept_stopping_events(
        &mut self,
        events: Vec<EventEnvelope>,
    ) -> Vec<EventEnvelope> {
        let accepted: Vec<_> = events
            .into_iter()
            .filter(|envelope| {
                self.matches_identity(&envelope.meta)
                    && matches!(
                        envelope.event,
                        ConversationEvent::MessageDone { .. }
                            | ConversationEvent::ToolUpdated { .. }
                            | ConversationEvent::ToolEnded { .. }
                            | ConversationEvent::TurnEnded { .. }
                            | ConversationEvent::BackgroundTaskEnded { .. }
                    )
                    && self
                        .seen
                        .insert((envelope.meta.generation, envelope.meta.sequence))
            })
            .collect();
        for envelope in &accepted {
            if let ConversationEvent::TurnEnded { turn_id, .. } = &envelope.event
                && self.root_turn.as_ref() == Some(turn_id)
            {
                self.root_turn = None;
            }
        }
        accepted
    }

    pub(super) fn pending_requests(&self) -> Vec<(String, EventMeta)> {
        self.requests
            .open_requests_in_generation(self.generation())
            .map(|request| (request.request_id.clone(), request.meta.clone()))
            .collect()
    }

    fn answer(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        approval: bool,
        cancelling_question: bool,
        deliver: impl FnOnce(&mut dyn Adapter) -> Result<(), AdapterError>,
    ) -> Result<(), ControllerError> {
        if meta.generation != self.generation() {
            return Err(ControllerError::StaleGeneration);
        }
        if !self.matches_identity(meta) {
            return Err(ControllerError::WrongIdentity);
        }
        let kind = &self.requests.current_mut(request_id, meta)?.kind;
        if matches!(kind, RequestKind::Approval { .. }) != approval {
            return Err(ControllerError::WrongRequestKind);
        }
        self.requests.begin_response(request_id, meta)?;
        let adapter = self
            .adapter
            .as_deref_mut()
            .expect("pending requests own an adapter");

        match deliver(adapter) {
            Ok(()) => {
                if cancelling_question {
                    self.requests.current_mut(request_id, meta)?.state = RequestState::Cancelled;
                } else {
                    self.requests.acknowledge(request_id, meta)?;
                }
                self.engine.apply(EngineTransition::ApprovalAnswered)?;
                Ok(())
            }
            Err(error) => {
                let not_written = if self.provider == ProviderId::Codex {
                    super::codex::answer_was_not_written(&error)
                } else if self.provider == ProviderId::Antigravity {
                    super::antigravity::answer_was_not_written(&error)
                } else {
                    cancelling_question
                };
                if not_written {
                    self.requests.current_mut(request_id, meta)?.state = RequestState::Pending;
                } else {
                    self.requests.mark_delivery_unknown(request_id, meta)?;
                    // DeliveryUnknown describes the provider acknowledgement, not
                    // a request that is still blocking the engine.  DSH emits
                    // its own resolution frame after writing the answer, but
                    // that frame is intentionally idempotent and cannot be the
                    // only place that releases the waiting gate.
                    if matches!(self.engine.state(), EngineState::Ready { waiting: true, .. }) {
                        self.engine.apply(EngineTransition::ApprovalAnswered)?;
                    }
                }
                Err(error.into())
            }
        }
    }

    /// Freezes writes before handing the adapter over for stop confirmation.
    pub(super) fn stop(&mut self) -> Result<Box<dyn Adapter>, ControllerError> {
        if self.adapter.is_none() {
            return Err(ControllerError::NotReady(*self.state()));
        }
        self.engine.apply(EngineTransition::StopRequested)?;
        self.requests.expire_generation(self.generation());
        Ok(self
            .adapter
            .take()
            .expect("stopping engine owns its adapter"))
    }

    pub(super) fn restore_adapter(&mut self, adapter: Box<dyn Adapter>) {
        debug_assert!(self.adapter.is_none());
        self.adapter = Some(adapter);
    }

    pub(super) fn confirm_stop(&mut self) {
        self.engine
            .apply(EngineTransition::StopConfirmed)
            .expect("confirmation follows a stop request");
    }

    pub(super) fn take_confirmed_local_stop(&mut self) -> Option<EventEnvelope> {
        debug_assert_eq!(*self.state(), EngineState::Stopped);
        let generation = self.generation();
        let sequence = self
            .seen
            .iter()
            .filter(|&&(run, _)| run == generation)
            .map(|&(_, sequence)| sequence)
            .max()?
            .checked_add(1)?;
        Some(EventEnvelope {
            meta: EventMeta {
                provider: self.provider,
                card_id: self.card_id.clone(),
                session_id: self.session_id.clone()?,
                generation,
                sequence,
            },
            event: ConversationEvent::TurnStoppedLocally {
                turn_id: self.root_turn.take()?,
            },
        })
    }

    pub(super) fn miss_stop_deadline(&mut self) {
        self.engine
            .apply(EngineTransition::StopTimedOut)
            .expect("the stop deadline is applied once");
    }

    pub(super) fn set_mode(&mut self, target: SwitchTarget) -> Result<(), ControllerError> {
        if self.mode == target {
            return Ok(());
        }
        if !self.can_start() {
            return Err(ControllerError::NotReady(*self.state()));
        }
        self.mode = target;
        Ok(())
    }

    pub(super) fn can_poll(&self) -> bool {
        self.session_id.is_some()
            && matches!(
                self.state(),
                EngineState::Starting | EngineState::Ready { .. }
            )
    }

    pub(super) fn poll(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<EventEnvelope>, ControllerError> {
        if !self.can_poll() {
            return Ok(Vec::new());
        }
        let adapter = self
            .adapter
            .as_mut()
            .expect("running engine owns its adapter");
        let mut accepted = Vec::new();
        for envelope in adapter.poll(timeout)? {
            if self.accept_event(&envelope)? {
                accepted.push(envelope);
            }
        }
        Ok(accepted)
    }

    fn can_start(&self) -> bool {
        self.adapter.is_some()
            && (matches!(self.state(), EngineState::Stopped)
                || (matches!(self.state(), EngineState::Starting) && !self.start_attempted))
    }

    fn matches_identity(&self, meta: &EventMeta) -> bool {
        meta.provider == self.provider
            && meta.card_id == self.card_id
            && Some(meta.session_id.as_str()) == self.session_id.as_deref()
            && meta.generation == self.generation()
    }

    fn accept_event(&mut self, envelope: &EventEnvelope) -> Result<bool, ControllerError> {
        use ConversationEvent::*;
        let EventEnvelope { meta, event } = envelope;
        if !self.matches_identity(meta) || !self.seen.insert((meta.generation, meta.sequence)) {
            return Ok(false);
        }

        let transition = match event {
            Ready if *self.state() == EngineState::Starting => EngineTransition::Started,
            Ready => return Ok(false),
            Error { .. } => return Ok(true),
            _ if !matches!(self.state(), EngineState::Ready { .. }) => return Ok(false),
            TurnStarted { turn_id } if self.root_turn.is_none() => {
                self.root_turn = Some(turn_id.clone());
                EngineTransition::TurnStarted
            }
            TurnStarted { .. } => return Ok(false),
            TurnEnded { turn_id, .. } if self.root_turn.as_ref() == Some(turn_id) => {
                self.root_turn = None;
                EngineTransition::TurnEnded
            }
            BackgroundTaskStarted { task_id, .. } => {
                if !self.background_tasks.insert(task_id.clone()) {
                    return Ok(false);
                }
                EngineTransition::BackgroundTaskStarted
            }
            BackgroundTaskEnded { task_id, .. } if self.background_tasks.remove(task_id) => {
                EngineTransition::BackgroundTaskEnded
            }
            ApprovalRequested {
                request_id,
                tool,
                input,
                options,
                ..
            } => {
                return self.register_request(
                    meta,
                    request_id,
                    RequestKind::Approval {
                        tool: tool.clone(),
                        input: input.clone(),
                        options: options.clone(),
                    },
                );
            }
            QuestionRequested {
                request_id,
                questions,
                ..
            } => {
                return self.register_request(
                    meta,
                    request_id,
                    RequestKind::Question {
                        questions: questions.clone(),
                    },
                );
            }
            RequestResolved {
                request_id,
                outcome,
            } => {
                let previous = self
                    .requests
                    .resolve_open(request_id, meta.generation, *outcome);
                if previous.is_none() {
                    return Ok(false);
                }
                // The provider may have accepted the answer without returning
                // a confirmation frame. Keep that uncertainty in the request
                // registry, but release the engine's waiting gate so the user
                // can continue the conversation.
                if matches!(self.engine.state(), EngineState::Ready { waiting: true, .. }) {
                    EngineTransition::ApprovalAnswered
                } else {
                    return Ok(true);
                }
            }
            _ => return Ok(true),
        };
        self.engine.apply(transition)?;
        Ok(true)
    }

    fn register_request(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        kind: RequestKind,
    ) -> Result<bool, ControllerError> {
        match self.requests.insert(PendingRequest {
            request_id: request_id.to_owned(),
            meta: meta.clone(),
            kind,
            state: RequestState::Pending,
        }) {
            Ok(()) => {
                self.engine.apply(EngineTransition::ApprovalPending)?;
                Ok(true)
            }
            Err(RequestError::Duplicate) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(any(test, feature = "conversation-fake"))]
pub(super) mod tests {
    use std::{
        sync::{Arc, Mutex, mpsc::Sender},
        time::Duration,
    };

    use super::SessionController;
    use crate::conversation::{
        fake::{FakeAdapter, FakeCalls},
        *,
    };

    fn setup() -> (
        SessionController,
        Sender<EventEnvelope>,
        Arc<Mutex<FakeCalls>>,
    ) {
        let adapter = FakeAdapter::scripted(Vec::new());
        let incoming = adapter.event_sender();
        let calls = adapter.calls();
        (
            SessionController::new("card-a".into(), ProviderId::Claude, Box::new(adapter)),
            incoming,
            calls,
        )
    }

    fn start(controller: &mut SessionController) -> EventMeta {
        controller
            .start(StartSpec {
                provider: ProviderId::Claude,
                card_id: "card-a".into(),
                generation: 0,
                cwd: ".".into(),
            })
            .unwrap();
        let ready = controller.poll(Duration::ZERO).unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].event, ConversationEvent::Ready);
        assert_eq!(ready[0].meta.provider, ProviderId::Claude);
        assert_eq!(ready[0].meta.card_id, "card-a");
        assert_eq!(ready[0].meta.session_id, "session-a");
        assert_eq!(ready[0].meta.generation, controller.generation());
        ready[0].meta.clone()
    }

    fn envelope(meta: &EventMeta, sequence: u64, event: ConversationEvent) -> EventEnvelope {
        let mut meta = meta.clone();
        meta.sequence = sequence;
        EventEnvelope { meta, event }
    }

    fn approval(meta: &EventMeta) -> EventEnvelope {
        envelope(
            meta,
            1,
            ConversationEvent::ApprovalRequested {
                tool_id: None,
                request_id: "r1".into(),
                tool: "Edit".into(),
                input: serde_json::json!({}),
                options: vec![],
                supports_updated_input: false,
            },
        )
    }

    fn input() -> SendInput {
        SendInput {
            text: "继续".into(),
            attachments: vec!["notes.txt".into()],
            intent: SendIntent::NewTurn,
        }
    }

    #[cfg_attr(test, test)]
    pub fn ready_binds_to_the_card_and_send_forwards_the_complete_input() {
        let (mut controller, _, calls) = setup();
        start(&mut controller);
        assert!(controller.send(input()).unwrap().accepted);
        assert_eq!(calls.lock().unwrap().sent, vec![input()]);
    }

    #[cfg_attr(test, test)]
    pub fn poll_deduplicates_source_sequences_without_losing_out_of_order_items() {
        let (mut controller, incoming, _) = setup();
        let identity = start(&mut controller);
        let message = |sequence, item_id: &str| {
            envelope(
                &identity,
                sequence,
                ConversationEvent::MessageDelta {
                    turn_id: "turn-a".into(),
                    item_id: item_id.into(),
                    text: "片段".into(),
                },
            )
        };
        let first = message(3, "item-b");
        let second = message(2, "item-a");
        let mut wrong_card = second.clone();
        wrong_card.meta.card_id = "card-b".into();
        for event in [wrong_card, first.clone(), second.clone(), first.clone()] {
            incoming.send(event).unwrap();
        }
        assert_eq!(
            controller.poll(Duration::ZERO).unwrap(),
            vec![first, second]
        );
    }

    #[cfg_attr(test, test)]
    pub fn stop_expires_pending_approval_before_the_adapter_can_be_interrupted() {
        let (mut controller, incoming, calls) = setup();
        let identity = start(&mut controller);
        let request = approval(&identity);
        incoming.send(request.clone()).unwrap();
        assert_eq!(
            controller.poll(Duration::ZERO).unwrap(),
            vec![request.clone()]
        );

        let _adapter = controller.stop().unwrap();
        assert_eq!(controller.state(), &EngineState::Stopping);
        assert_eq!(
            controller.requests.state("r1", identity.generation),
            Some(RequestState::Expired)
        );
        assert!(controller.send(input()).is_err());
        assert!(
            controller
                .answer_approval(&request.meta, "r1", ApprovalDecision::Cancel)
                .is_err()
        );
        assert!(calls.lock().unwrap().approvals.is_empty());
    }

    #[cfg_attr(test, test)]
    pub fn approval_checks_generation_and_full_identity_before_delivering_once() {
        let (mut controller, incoming, calls) = setup();
        let identity = start(&mut controller);
        let request = approval(&identity);
        incoming.send(request.clone()).unwrap();
        controller.poll(Duration::ZERO).unwrap();

        let mut stale = request.meta.clone();
        stale.generation -= 1;
        assert_eq!(
            controller.answer_approval(&stale, "r1", ApprovalDecision::Cancel),
            Err(ControllerError::StaleGeneration)
        );

        let mut wrong_sequence = request.meta.clone();
        wrong_sequence.sequence += 1;
        assert!(
            controller
                .answer_approval(&wrong_sequence, "r1", ApprovalDecision::Cancel)
                .is_err()
        );
        assert!(calls.lock().unwrap().approvals.is_empty());

        controller
            .answer_approval(&request.meta, "r1", ApprovalDecision::Cancel)
            .unwrap();
        assert!(
            controller
                .answer_approval(&request.meta, "r1", ApprovalDecision::Cancel)
                .is_err()
        );
        assert_eq!(
            calls.lock().unwrap().approvals,
            vec![(request.meta, "r1".into(), ApprovalDecision::Cancel)]
        );
    }

    #[cfg_attr(test, test)]
    pub fn question_answers_are_delivered_only_to_the_matching_request() {
        let (mut controller, incoming, calls) = setup();
        let identity = start(&mut controller);
        let request = envelope(
            &identity,
            2,
            ConversationEvent::QuestionRequested {
                tool_id: None,
                cancel_supported: true,
                request_id: "question-a".into(),
                questions: vec![],
            },
        );
        incoming.send(request.clone()).unwrap();
        controller.poll(Duration::ZERO).unwrap();
        assert_eq!(
            controller.answer_approval(&request.meta, "question-a", ApprovalDecision::Cancel),
            Err(ControllerError::WrongRequestKind)
        );
        let answers = vec![QuestionAnswer {
            question_id: "q1".into(),
            selected_option_ids: vec!["one".into(), "two".into()],
            free_text: Some("补充".into()),
        }];
        controller
            .answer_question(&request.meta, "question-a", answers.clone())
            .unwrap();
        let mut stale = request.meta.clone();
        stale.generation -= 1;
        assert_eq!(
            controller.answer_question(&stale, "question-a", answers.clone()),
            Err(ControllerError::StaleGeneration)
        );
        let calls = calls.lock().unwrap();
        assert!(calls.approvals.is_empty());
        assert_eq!(
            calls.questions,
            vec![(request.meta, "question-a".into(), answers)]
        );
        assert!(matches!(
            controller.state(),
            EngineState::Ready { waiting: false, .. }
        ));
    }

    #[cfg_attr(test, test)]
    pub fn delivery_unknown_releases_waiting_but_preserves_request_state() {
        let (mut controller, incoming, _) = setup();
        let identity = start(&mut controller);
        let request = approval(&identity);
        incoming.send(request.clone()).unwrap();
        controller.poll(Duration::ZERO).unwrap();
        incoming
            .send(envelope(
                &identity,
                2,
                ConversationEvent::RequestResolved {
                    request_id: "r1".into(),
                    outcome: RequestOutcome::DeliveryUnknown,
                },
            ))
            .unwrap();
        let events = controller.poll(Duration::ZERO).unwrap();
        assert!(matches!(
            events.as_slice(),
            [EventEnvelope {
                event: ConversationEvent::RequestResolved {
                    outcome: RequestOutcome::DeliveryUnknown,
                    ..
                },
                ..
            }]
        ));
        assert!(matches!(
            controller.state(),
            EngineState::Ready { waiting: false, .. }
        ));
        assert_eq!(
            controller.requests.state("r1", identity.generation),
            Some(RequestState::DeliveryUnknown)
        );
    }

    #[cfg_attr(test, test)]
    pub fn dsh_delivery_unknown_and_completed_turn_return_to_idle() {
        let (mut controller, incoming, _) = setup();
        let identity = start(&mut controller);
        let request = approval(&identity);
        incoming.send(request).unwrap();
        controller.poll(Duration::ZERO).unwrap();

        let events = [
            envelope(
                &identity,
                2,
                ConversationEvent::TurnStarted {
                    turn_id: "turn-dsh".into(),
                },
            ),
            envelope(
                &identity,
                3,
                ConversationEvent::RequestResolved {
                    request_id: "r1".into(),
                    outcome: RequestOutcome::DeliveryUnknown,
                },
            ),
            envelope(
                &identity,
                4,
                ConversationEvent::MessageDone {
                    turn_id: "turn-dsh".into(),
                    item_id: "assistant-dsh".into(),
                    role: MessageRole::Assistant,
                    text: "已完成".into(),
                },
            ),
            envelope(
                &identity,
                5,
                ConversationEvent::TurnEnded {
                    detail: None,
                    turn_id: "turn-dsh".into(),
                    reason: TurnEndReason::Completed,
                },
            ),
        ];
        for event in events {
            incoming.send(event).unwrap();
        }
        controller.poll(Duration::ZERO).unwrap();
        assert_eq!(
            controller.state(),
            &EngineState::Ready {
                waiting: false,
                idle: true,
                root_running: false,
                background_tasks: 0,
            }
        );
    }

    #[cfg_attr(test, test)]
    pub fn ordinary_completed_turn_returns_to_idle() {
        let (mut controller, incoming, _) = setup();
        let identity = start(&mut controller);
        for (sequence, event) in [
            (
                1,
                ConversationEvent::TurnStarted {
                    turn_id: "turn-ordinary".into(),
                },
            ),
            (
                2,
                ConversationEvent::MessageDone {
                    turn_id: "turn-ordinary".into(),
                    item_id: "assistant-ordinary".into(),
                    role: MessageRole::Assistant,
                    text: "完成".into(),
                },
            ),
            (
                3,
                ConversationEvent::TurnEnded {
                    detail: None,
                    turn_id: "turn-ordinary".into(),
                    reason: TurnEndReason::Completed,
                },
            ),
        ] {
            incoming.send(envelope(&identity, sequence, event)).unwrap();
        }
        controller.poll(Duration::ZERO).unwrap();
        assert_eq!(
            controller.state(),
            &EngineState::Ready {
                waiting: false,
                idle: true,
                root_running: false,
                background_tasks: 0,
            }
        );
    }

    #[cfg_attr(test, test)]
    pub fn mode_selection_is_locked_while_the_engine_is_live() {
        let (mut controller, _, _) = setup();
        controller.set_mode(SwitchTarget::Terminal).unwrap();
        assert_eq!(
            controller.start(StartSpec {
                provider: ProviderId::Claude,
                card_id: "card-a".into(),
                generation: 0,
                cwd: ".".into(),
            }),
            Err(ControllerError::UnsupportedMode(SwitchTarget::Terminal))
        );
        controller.set_mode(SwitchTarget::Conversation).unwrap();
        start(&mut controller);
        assert!(matches!(
            controller.set_mode(SwitchTarget::Terminal),
            Err(ControllerError::NotReady(EngineState::Ready { .. }))
        ));
    }
}
