use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex, OnceLock,
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use super::{
    Adapter, AdapterError, ApprovalDecision, ControllerError, ConversationEvent, EngineState,
    EventEnvelope, EventMeta, ProviderId, QuestionAnswer, RequestOutcome, SendInput, SendIntent,
    SendReceipt, StartSpec, SwitchTarget, controller::SessionController,
};

const POLL_WAIT: Duration = Duration::from_millis(50);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum WorkerCommand {
    Start(StartSpec),
    Send(SendInput),
    AnswerApproval {
        meta: EventMeta,
        request_id: String,
        decision: ApprovalDecision,
    },
    AnswerQuestion {
        meta: EventMeta,
        request_id: String,
        answers: Vec<QuestionAnswer>,
    },
    CancelQuestion {
        meta: EventMeta,
        request_id: String,
    },
    Stop,
    Switch(SwitchTarget),
    Shutdown,
    Poll,
}

#[derive(Debug, Clone, PartialEq)]
pub enum WorkerEvent {
    Facts(super::restore::RestoreFacts, Option<std::path::PathBuf>),
    SentImages(EventMeta, crate::protocol::SentImages),
    /// Only used to pair a verified response with its question in a text continuation.
    QuestionSubmission(EventMeta, String, Vec<QuestionAnswer>),
    Envelope(EventEnvelope),
    State(EngineState),
    Receipt(SendReceipt),
    Error(ControllerError),
}

struct PathProbe {
    generation: u64,
    scope: String,
    reply: Sender<Option<super::codex::PathDestination>>,
}

enum WorkerRequest {
    McpInventory(u64,Sender<Option<Vec<crate::protocol::McpServer>>>),
    SkillText(u64,Option<(String,String)>,Sender<Option<String>>),
    ProbePaths(PathProbe),
    RestoreAcp(EventMeta, Box<super::restore::RestoreFacts>, Sender<Option<super::restore::RestoreFacts>>),
    ProbeDetach(u64, Sender<Option<super::restore::RestoreFacts>>),
    Discover(u64, bool),
    RefreshModels(u64, Sender<()>),
    InterruptMaterial(String, String, Sender<crate::protocol::OperationOutcome>),
    Operation(
        super::CheckedOperation,
        Sender<crate::protocol::OperationOutcome>,
    ),
    Local(WorkerCommand),
    Resume(StartSpec, String),
    PreflightStop {
        detach: Option<(u64, super::restore::RestoreFacts)>,
        approved: Option<super::switching::SwitchActivity>,
        handoff: Option<WorkerDrain>,
        reply: Sender<super::switching::SwitchActivity>,
    },
    CheckedSend {
        generation: u64,
        command: WorkerCommand,
        reply: Sender<Result<SendReceipt, ControllerError>>,
    },
}

#[derive(Default, Clone, PartialEq, Eq)]
pub(crate) struct MenuSnapshot {
    pub compact: bool,
    pub steer: bool,
    pub feedback_ready: bool,
    pub review_ready: bool,
    pub codex_plan_change: bool,
    pub codex_profiles: Vec<crate::protocol::CodexProfile>,
    pub codex_goal: Option<crate::protocol::GoalView>,
    pub permission: Option<(u64, crate::protocol::PermissionFact)>,
    pub model: Option<crate::protocol::ModelOptions>,
    pub reasoning: Option<crate::protocol::ModelOptions>,
    pub speed: Option<crate::protocol::ModelOptions>,
    pub material_scope: Option<String>,
    pub workspace: Option<super::WorkspaceInput>,
    pub permission_source: Option<String>,
}
type DiscoverySlot = Arc<Mutex<Option<(u64, Arc<crate::protocol::Discovery>)>>>;
type ModelSlot = Arc<Mutex<MenuSnapshot>>;
struct Readback {
    op: super::CheckedOperation,
    reply: Sender<crate::protocol::OperationOutcome>,
    deadline: Instant,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum StopReason {
    Close,
    Failure,
    User,
    Handoff,
}

type WorkerExit = Result<(), ControllerError>;

enum WorkerState {
    Running(JoinHandle<WorkerExit>),
    Finished(WorkerExit),
}

pub(crate) struct WorkerJoin(Mutex<WorkerState>);

impl WorkerJoin {
    pub(crate) fn join(&self) -> WorkerExit {
        let mut state = self.0.lock().unwrap();
        if let WorkerState::Finished(result) = &*state {
            return result.clone();
        }
        let gone = WorkerState::Finished(Err(ControllerError::WorkerGone));
        let WorkerState::Running(thread) = std::mem::replace(&mut *state, gone) else {
            unreachable!()
        };
        let result = thread.join().unwrap_or(Err(ControllerError::WorkerGone));
        *state = WorkerState::Finished(result.clone());
        result
    }

    pub(crate) fn finished_ok(&mut self) -> bool {
        match self.0.get_mut().unwrap() {
            WorkerState::Running(thread) if !thread.is_finished() => false,
            _ => self.join().is_ok(),
        }
    }
}

pub struct WorkerHandle {
    pub(crate) checkpoints: super::checkpoints::Tracker,
    pub(crate) discovery: DiscoverySlot,
    pub(crate) models: ModelSlot,
    pub(crate) supports_materials: bool,
    pub(crate) supports_steer: bool,
    pub(crate) supports_interrupt: bool,
    pub(crate) supports_compact: bool,
    commands: Sender<WorkerRequest>,
    thread: WorkerJoin,
    shutdown: super::ShutdownSignal,
}

impl WorkerHandle {
    pub(crate) fn mcp_inventory(
        &self,
        generation: u64,
    ) -> Receiver<Option<Vec<crate::protocol::McpServer>>> {
        let (send, rx) = mpsc::channel();
        let _ = self
            .commands
            .send(WorkerRequest::McpInventory(generation, send));
        rx
    }
    pub(crate) fn skill_text(&self,generation:u64,skill:Option<(String,String)>)->Receiver<Option<String>> {
        let (send,receive)=mpsc::channel();
        let _=self.commands.send(WorkerRequest::SkillText(generation,skill,send));
        receive
    }

    pub(crate) fn probe_paths(&self, generation: u64, scope: String) -> Receiver<Option<super::codex::PathDestination>> {
        let (reply, rx) = mpsc::channel();
        let _ = self.commands.send(WorkerRequest::ProbePaths(PathProbe { generation, scope, reply }));
        rx
    }
    pub(crate) fn restore_acp(
        &self, meta: EventMeta, target: super::restore::RestoreFacts,
    ) -> Receiver<Option<super::restore::RestoreFacts>> {
        let (tx, rx) = mpsc::channel();
        let _ = self.commands.send(WorkerRequest::RestoreAcp(meta, Box::new(target), tx));
        rx
    }

    pub(crate) fn probe_detach(&self, generation: u64) -> Receiver<Option<super::restore::RestoreFacts>> {
        let (reply, completion) = mpsc::channel();
        let _ = self.commands.send(WorkerRequest::ProbeDetach(generation, reply));
        completion
    }

    pub(crate) fn discover(&self, generation: u64, retry: bool) {
        let _ = self.commands.send(WorkerRequest::Discover(generation, retry));
    }
    pub(crate) fn refresh_models(&self, generation: u64) -> Receiver<()> {
        let (done, completion) = mpsc::channel();
        let _ = self
            .commands
            .send(WorkerRequest::RefreshModels(generation, done));
        completion
    }
    pub(crate) fn interrupt_material(
        &self,
        original: String,
        turn: String,
    ) -> Result<Receiver<crate::protocol::OperationOutcome>, ControllerError> {
        let (tx, rx) = mpsc::channel();
        self.commands
            .send(WorkerRequest::InterruptMaterial(original, turn, tx))
            .map_err(|_| ControllerError::WorkerGone)?;
        Ok(rx)
    }
    pub(crate) fn operation(
        &self,
        op: super::CheckedOperation,
    ) -> Result<Receiver<crate::protocol::OperationOutcome>, ControllerError> {
        let (tx, rx) = mpsc::channel();
        self.commands
            .send(WorkerRequest::Operation(op, tx))
            .map_err(|_| ControllerError::WorkerGone)?;
        Ok(rx)
    }
    pub fn send_command(&self, command: WorkerCommand) -> Result<(), ControllerError> {
        if matches!(command, WorkerCommand::Shutdown) {
            self.shutdown.request();
        }
        self.commands
            .send(WorkerRequest::Local(command))
            .map_err(|_| ControllerError::WorkerGone)
    }

    pub(crate) fn resume(&self, spec: StartSpec, id: String) -> Result<(), ControllerError> {
        self.commands
            .send(WorkerRequest::Resume(spec, id))
            .map_err(|_| ControllerError::WorkerGone)
    }

    pub(crate) fn preflight_stop(
        &self,
        approved: Option<super::switching::SwitchActivity>,
        stop: bool,
    ) -> Result<
        (
            Receiver<super::switching::SwitchActivity>,
            Option<SwitchDrain>,
        ),
        ControllerError,
    > {
        self.preflight_stop_checked(approved, stop, None)
    }

    pub(crate) fn preflight_stop_checked(
        &self,
        approved: Option<super::switching::SwitchActivity>,
        stop: bool,
        detach: Option<(u64, super::restore::RestoreFacts)>,
    ) -> Result<(Receiver<super::switching::SwitchActivity>, Option<SwitchDrain>), ControllerError> {
        let (reply, result) = mpsc::channel();
        let (handoff, drain) = if stop {
            let (sealed, drained) = mpsc::channel();
            let (close, release) = mpsc::channel();
            let close = Arc::new(close);
            (
                Some(WorkerDrain {
                    sealed,
                    release,
                    unblock: Arc::downgrade(&close),
                }),
                Some(SwitchDrain { drained, close }),
            )
        } else {
            (None, None)
        };
        self.commands
            .send(WorkerRequest::PreflightStop {
                detach,
                approved,
                handoff,
                reply,
            })
            .map_err(|_| ControllerError::WorkerGone)?;
        Ok((result, drain))
    }

    pub(crate) fn send_checked(
        &self,
        generation: u64,
        input: SendInput,
    ) -> Result<Receiver<Result<SendReceipt, ControllerError>>, ControllerError> {
        let (reply, result) = mpsc::channel();
        self.commands
            .send(WorkerRequest::CheckedSend {
                generation,
                command: WorkerCommand::Send(input),
                reply,
            })
            .map_err(|_| ControllerError::WorkerGone)?;
        Ok(result)
    }

    pub(crate) fn request_shutdown(&self) {
        // An already exited worker can no longer receive; join is authoritative.
        let _ = self.send_command(WorkerCommand::Shutdown);
    }

    pub(crate) fn shutdown_result(&self) -> Option<Result<(), ControllerError>> {
        if matches!(&*self.thread.0.lock().unwrap(), WorkerState::Running(t) if !t.is_finished()) {
            None
        } else { Some(self.join_shutdown()) }
    }

    pub(crate) fn join_shutdown(&self) -> Result<(), ControllerError> {
        self.thread.join()
    }

    pub(crate) fn retire(self) -> WorkerJoin {
        self.request_shutdown();
        self.thread
    }

    /// Bypasses the cached graceful shutdown result and operates on independently
    /// retained OS resources. Call from cleanup work, never the UI thread.
    pub fn force_reclaim(&self) -> anyhow::Result<()> {
        self.request_shutdown();
        // WorkerJoin deliberately keeps its mutex while joining. Never acquire
        // it here: graceful shutdown may be blocked on the resource we must kill.
        self.shutdown.1.force_reclaim()
    }

    /// Only a disconnected remote connection with a fresh stop_unconfirmed
    /// result may offer the explicit abandon-tracking confirmation.
    pub fn can_abandon_remote(&self) -> bool {
        self.shutdown.1.can_abandon_remote()
    }

    pub fn shutdown(&self) -> Result<(), ControllerError> {
        self.request_shutdown();
        self.join_shutdown()
    }
}

pub struct ConversationWorker {
    checkpoints: super::checkpoints::Tracker,
    discovery: DiscoverySlot,
    discovering: Option<u64>,
    model_readers: Vec<Sender<()>>,
    models: ModelSlot,
    path_probe: Option<PathProbe>,
    readback: Option<Readback>,
    material: Option<Readback>,
    timed_out: Option<Readback>,
    controller: SessionController,
    commands: Receiver<WorkerRequest>,
    events: Sender<WorkerEvent>,
    card: Arc<CardOwner>,
    published_state: Option<EngineState>,
    stop: Option<PendingStop>,
    shutdown: super::ShutdownSignal,
    closing: bool,
    close_error: Option<ControllerError>,
}

impl ConversationWorker {
    pub fn spawn(
        card_id: String,
        provider: ProviderId,
        mut adapter: Box<dyn Adapter>,
    ) -> (WorkerHandle, Receiver<WorkerEvent>) {
        let checkpoints = super::checkpoints::Tracker::default();
        let shutdown = super::ShutdownSignal::default();
        adapter.set_shutdown_signal(shutdown.clone());
        let discovery: DiscoverySlot = Default::default();
        let models = Arc::new(Mutex::new(MenuSnapshot::default()));
        let supports_steer = adapter.supports_steer();
        let supports_interrupt = adapter.supports_interrupt();
        let supports_compact = adapter.supports_compact();
        let (command_tx, commands) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();

        let result = if let Some(card) = CardOwner::claim(&card_id) {
            let worker = Self {
                checkpoints:checkpoints.clone(),
                discovery: discovery.clone(),
                discovering: None,
                model_readers: Vec::new(),
                models: models.clone(),
                path_probe: None,
                readback: None,
                material: None,
                timed_out: None,
                controller: SessionController::new(card_id, provider, adapter),
                commands,
                events: event_tx.clone(),
                card: Arc::new(card),
                published_state: None,
                stop: None,
                shutdown: shutdown.clone(),
                closing: false,
                close_error: None,
            };
            thread::Builder::new()
                .name("matou-conversation".into())
                .spawn(move || worker.run())
                .map_err(|error| ControllerError::WorkerStartFailed(error.to_string()))
        } else {
            drop(commands);
            Err(ControllerError::CardAlreadyOwned)
        };

        let thread = match result {
            Ok(thread) => WorkerState::Running(thread),
            Err(error) => {
                let _ = event_tx.send(WorkerEvent::Error(error.clone()));
                WorkerState::Finished(Err(error))
            }
        };
        (
            WorkerHandle {
                supports_materials: true, // independent policy mask; capability comes from the live session
                supports_steer,
                supports_interrupt,
                supports_compact,
                discovery,
                models,
                checkpoints,
                commands: command_tx,
                thread: WorkerJoin(Mutex::new(thread)),
                shutdown,
            },
            events,
        )
    }

    fn run(mut self) -> Result<(), ControllerError> {
        self.publish_state();
        loop {
            self.advance_stop(false);
            if self.closing {
                if matches!(
                    self.controller.state(),
                    EngineState::Starting | EngineState::Ready { .. }
                ) {
                    self.begin_stop();
                }
                if self.stop.as_ref().is_none_or(|stop| stop.timed_out) {
                    break;
                }
                // No owner poll will release a handoff after shutdown. A weak
                // sender preserves disconnect-on-drop during ordinary switches.
                if let Some(close) = self
                    .stop
                    .as_mut()
                    .and_then(|s| s.unblock.take())
                    .and_then(|weak| weak.upgrade())
                {
                    let _ = close.send(());
                }
                self.advance_stop(true);
                continue;
            }

            match self.commands.try_recv() {
                Ok(command) => self.dispatch_request(command),
                Err(TryRecvError::Disconnected) => self.close(),
                // Defer optional discovery until all queued user commands have run.
                Err(TryRecvError::Empty) if self.path_probe_ready() => {
                    if self.controller.can_poll() { self.poll(Duration::ZERO); }
                    if self.path_probe_ready() {
                        let probe = self.path_probe.take().unwrap();
                        let result = self.controller.path_destination(probe.generation, &probe.scope);
                        self.publish_state();
                        let _ = probe.reply.send(result);
                    }
                }
                Err(TryRecvError::Empty) if self.controller.can_poll() => {
                    let deadline = Instant::now() + POLL_WAIT;
                    if !self.poll(POLL_WAIT) && !self.closing {
                        self.wait_for_command(deadline.saturating_duration_since(Instant::now()));
                    }
                }
                Err(TryRecvError::Empty) if self.stop.is_some() => {
                    self.wait_for_command(self.command_wait());
                }
                Err(TryRecvError::Empty) => match self.commands.recv() {
                    Ok(command) => self.dispatch_request(command),
                    Err(_) => self.close(),
                },
            }
        }
        if let Some(error) = self.close_error {
            return Err(error);
        }
        if *self.controller.state() != EngineState::Stopped {
            return Err(ControllerError::NotReady(*self.controller.state()));
        }
        Ok(())
    }

    // Leave the reply channel open while busy and use the normal blocking
    // poll below. Only an actual capability check may report unsupported.
    fn path_probe_ready(&self) -> bool {
        self.path_probe.is_some()
            && !self.closing
            && !self.shutdown.requested()
            && self.stop.is_none()
            && self.material.is_none()
            && self.timed_out.is_none()
            && self.readback.is_none()
            && !self.controller.path_probe_busy()
    }

    // ACP resets session-local controls on resume. Keep all input locked while
    // restoring the last writer's settings, with the permission restriction first.
    fn restore_acp(
        &mut self, meta: EventMeta, target: &super::restore::RestoreFacts,
    ) -> Option<super::restore::RestoreFacts> {
        use crate::protocol::{AgMode, OperationOutcome, PermissionFact::Antigravity};
        let idle = |worker: &Self| {
            !worker.closing && !worker.shutdown.requested() && worker.stop.is_none()
                && worker.material.is_none() && worker.timed_out.is_none() && worker.readback.is_none()
                && matches!(worker.controller.state(), EngineState::Ready { idle: true, .. })
        };
        if self.controller.provider() != ProviderId::Antigravity || !self.controller.can_poll() {
            return None;
        }
        self.poll(Duration::ZERO);
        let generation = meta.generation;
        let (live, from) = self.controller.permission_fact()?;
        let required = target.permission?;
        if !idle(self) || live != generation || self.controller.restore_facts()?.id != target.id {
            return None;
        }
        if from != required {
            if from != Antigravity(AgMode::Default) {
                return None;
            }
            let source = self.controller.permission_source()?;
            let id = uuid::Uuid::new_v4().to_string();
            let op = match required {
                Antigravity(AgMode::Plan) => {
                    super::CheckedOperation::permission(meta.clone(), id, source, from)
                }
                Antigravity(AgMode::AcceptEdits) => super::CheckedOperation::permission_target(
                    meta.clone(),
                    id,
                    source,
                    from,
                    "accept-edits".into(),
                ),
                Antigravity(AgMode::Auto) => {
                    super::CheckedOperation::restore_ag_auto(meta.clone(), id, source)
                }
                _ => return None,
            };
            let ack = self.controller.execute_checked(&op).ok()?;
            if !ack.accepted() || ack.op_id() != op.op_id() || ack.native_id().is_none() {
                return None;
            }
            self.poll(Duration::ZERO);
            if self.controller.model_result(&op) != Some(OperationOutcome::Applied) {
                return None;
            }
        }
        let authorized = |w: &Self| idle(w)
            && w.controller.permission_fact() == Some((generation, required));
        // Switching models can change the effort menu. Ask for fresh choices
        // each time. A retired value must go through the normal diff dialog.
        let deadline = Instant::now() + Duration::from_secs(3);
        for (key, value) in [("model", target.model.as_ref()?), ("effort", target.effort.as_ref()?)] {
            if !authorized(self) { return None; }
            let facts = self.controller.restore_facts()?;
            let (current, menu) = if key == "model" {
                (facts.model.as_ref()?, self.controller.model_options())
            } else {
                (facts.effort.as_ref()?, self.controller.reasoning_options())
            };
            if current == value { continue; }
            let Some(menu) = menu else { break };
            if menu.option != key || menu.current != *current { return None; }
            if !menu.values.contains(value) { break; }
            let op = super::CheckedOperation::model(
                meta.clone(), uuid::Uuid::new_v4().to_string(), &menu, value.clone(),
            );
            let ack = self.controller.execute_checked(&op).ok()?;
            if ack.op_id() != op.op_id() { return None; }
            // Config writes acknowledge enqueue only. Require the correlated
            // RPC response and the live permission after processing notices.
            loop {
                if !idle(self) || Instant::now() >= deadline { return None; }
                self.poll(POLL_WAIT);
                match self.controller.model_result(&op) {
                    None => continue,
                    Some(OperationOutcome::Applied) if authorized(self) => {
                        if self.controller.restore_facts().is_some() { break; }
                    }
                    _ => return None,
                }
            }
        }
        self.poll(Duration::ZERO);
        authorized(self).then(|| self.controller.restore_facts())?
    }

    fn dispatch_request(&mut self, request: WorkerRequest) {
        match request {
            WorkerRequest::McpInventory(generation, reply) => {
                let entries = if generation == self.controller.generation() {
                    self.controller.mcp_inventory()
                }else{None};
                let _=reply.send(entries);
            }
            WorkerRequest::SkillText(generation,skill,reply)=>{
                let text=if generation==self.controller.generation() {
                    self.controller.skill_text(skill)
                } else {None};
                self.publish_discovery(false);
                let _=reply.send(text);
            }
            WorkerRequest::ProbePaths(probe) => self.path_probe = Some(probe),
            WorkerRequest::RestoreAcp(meta, target, reply) => {
                let _ = reply.send(self.restore_acp(meta, &target));
            }
            WorkerRequest::ProbeDetach(generation, reply) => {
                if self.controller.can_poll() { self.poll(Duration::ZERO); }
                let facts = if self.material.is_none() && self.timed_out.is_none() && self.readback.is_none() {
                    self.controller.preflight_detach(generation)
                } else { None };
                let _ = reply.send(facts);
            }
            WorkerRequest::Discover(generation, retry) => {
                if generation == self.controller.generation() {
                    self.discovering = Some(generation);
                    self.publish_discovery(retry);
                }
            }
            WorkerRequest::RefreshModels(generation, done) => {
                if self.controller.can_poll() {
                    self.poll(Duration::ZERO);
                }
                self.controller.refresh_models(generation);
                self.model_readers.push(done);
                self.publish_state();
            }
            WorkerRequest::InterruptMaterial(original, turn, reply) => {
                if self.controller.can_poll() {
                    self.poll(Duration::ZERO);
                }
                let target = self
                    .material
                    .as_ref()
                    .or(self.timed_out.as_ref())
                    .filter(|m| m.op.op_id() == original)
                    .map(|m| m.op.meta());
                let result = match target {
                    Some(meta) => self.controller.interrupt_material(meta, &turn),
                    None => crate::protocol::OperationOutcome::Rejected,
                };
                if self.controller.can_poll() {
                    self.poll(Duration::ZERO);
                }
                let _ = reply.send(result);
                self.publish_state();
            }
            WorkerRequest::Operation(op, reply) => {
                use crate::protocol::OperationOutcome::*;
                if self.controller.can_poll() {
                    self.poll(Duration::ZERO);
                }
                use super::CheckedAction::*;
                // Stopping a running task must not wait for verification
                // of that same operation. Leave its readback in place.
                let stopping = matches!(op.action(), Turn { guidance: None, .. })
                    && self.readback.as_ref().is_some_and(|pending|
                        matches!(pending.op.action(), CodexCompact | ClaudeCompact { .. } | AntigravityCompact { .. } | Skill { .. } | SessionGoal { .. }));
                if self.material.is_some() || self.readback.is_some() && !stopping {
                    let _ = reply.send(Rejected);
                    return;
                }
                if matches!(op.action(), NativeMaterials | Skill{..} | DshPlanTask{..} | AntigravityPlan{..}
                    | SessionGoal {choice: crate::protocol::GoalChoice::StartNative, ..})
                    && matches!(self.controller.state(),EngineState::Ready{idle:true,..}) {
                    self.checkpoints.before();
                }
                let result = match self.controller.execute_checked(&op) {
                    Ok(ack) if ack.op_id() != op.op_id() => Unknown,
                    Ok(ack)
                        if ack.accepted()
                            && matches!(op.action(), SessionGoal { .. } | ClaudeRename(_))
                            && self.controller.provider() == ProviderId::Claude =>
                    {
                        self.readback = Some(Readback {
                            op,
                            reply,
                            deadline: Instant::now() + Duration::from_secs(15),
                        });
                        self.publish_state();
                        return;
                    }
                    Ok(ack) if ack.accepted() && matches!(op.action(), SessionGoal{..})
                        && self.controller.provider()==ProviderId::Antigravity => Accepted,
                    Ok(ack)
                        if matches!(
                            op.action(),
                            ClaudeSetModel { .. } | ClaudeSetEffort { .. } | CodexSetting { .. }
                                | DshSetting { .. } | DshCompact | DshFeedback { .. } | DshArchive { .. }
                                | SessionPlan { .. } | DshPlanTask { .. } | SessionGoal { .. }
                                | Permission { .. } | PermissionTarget { .. } | CodexProfile { .. }
                        ) =>
                    {
                        if !ack.accepted() {
                            Rejected
                        } else {
                            self.controller.model_result(&op).unwrap_or(Unknown)
                        }
                    }
                    Ok(ack)
                        if matches!(op.action(), NativeMaterials)
                            && self.controller.provider() == ProviderId::Antigravity
                            && !ack.accepted()
                            && ack.native_id().is_none() =>
                    {
                        #[cfg(test)]
                        let wait = Duration::from_secs(2);
                        #[cfg(not(test))]
                        let wait = Duration::from_secs(60);
                        self.timed_out = None;
                        self.material = Some(Readback {
                            op: op.into_material_receipt(),
                            reply,
                            deadline: Instant::now() + wait,
                        });
                        self.publish_state();
                        return;
                    }
                    Ok(_)
                        if matches!(op.action(), NativeMaterials)
                            && self.controller.provider() == ProviderId::Antigravity =>
                    {
                        Unknown
                    }
                    Ok(ack) if ack.accepted() && matches!(op.action(), ClaudeReloadPlugins | CodexFeedback(_)) => Applied,
                    Ok(ack) if ack.accepted() && matches!(op.action(), AntigravityUsage { .. }) => {
                        self.readback = Some(Readback {
                            op, reply, deadline: Instant::now() + Duration::from_secs(5),
                        });
                        self.publish_state();
                        return;
                    }
                    Ok(ack) if ack.accepted() && self.controller.provider() == ProviderId::Claude
                        && op.source() == "mcp" && matches!(op.action(), Skill { .. }) => {
                        self.readback = Some(Readback {
                            op, reply, deadline: Instant::now() + Duration::from_secs(120),
                        });
                        self.publish_state();
                        return;
                    }
                    Ok(ack) if ack.accepted() && self.controller.provider() == ProviderId::Antigravity
                        && matches!(op.action(), Skill { .. }) => {
                        self.readback = Some(Readback {
                            op, reply, deadline: Instant::now() + Duration::from_secs(10),
                        });
                        self.publish_state();
                        return;
                    }
                    Ok(ack) if ack.accepted() && matches!(op.action(), CodexCompact | ClaudeCompact { .. } | AntigravityCompact { .. }) => {
                        self.readback = Some(Readback {
                            op,
                            reply,
                            deadline: Instant::now() + Duration::from_secs(120),
                        });
                        self.publish_state();
                        return;
                    }
                    Ok(ack) if ack.accepted() => {
                        if let Some(images) = ack.images {
                            self.publish(WorkerEvent::SentImages(op.meta().clone(), images));
                        }
                        Accepted
                    }
                    Ok(_) if matches!(op.action(), AntigravitySetConfig { .. }) => {
                        self.readback = Some(Readback {
                            op,
                            reply,
                            deadline: Instant::now() + Duration::from_secs(3),
                        });
                        self.publish_state();
                        return;
                    }
                    Ok(_) => Rejected,
                    Err(ControllerError::Adapter(e))
                        if matches!(op.action(), CodexCompact | ClaudeCompact { .. } | AntigravityCompact { .. }) && e.code == "no_history" => NoHistory,
                    Err(ControllerError::Adapter(e))
                        if e.code != "unsupported" && e.code != "rpc_rejected" =>
                    {
                        Unknown
                    }
                    Err(_) => Rejected,
                };
                self.publish_state();
                let _ = reply.send(result);
            }
            WorkerRequest::Local(command) => self.dispatch(command),
            WorkerRequest::Resume(spec, id) => {
                if let Err(error) = self.controller.resume(spec, id) {
                    self.publish(WorkerEvent::Error(error));
                    self.begin_stop();
                }
                self.publish_state();
            }
            WorkerRequest::PreflightStop {
                detach,
                approved,
                handoff,
                reply,
            } => {
                for _ in 0..4 {
                    if !self.controller.can_poll() || !self.poll(Duration::ZERO) {
                        break;
                    }
                }
                // Recheck after the owner has frozen input, immediately before
                // taking the adapter out of its controller. No implicit stop.
                if let Some((generation, facts)) = detach
                    && (self.material.is_some() || self.timed_out.is_some() || self.readback.is_some()
                        || self.controller.preflight_detach(generation).as_ref() != Some(&facts)) {
                    return;
                }
                let activity = self.controller.switch_activity();
                if let Some(handoff) = handoff
                    && (!(activity.pending || activity.running)
                        || approved.as_ref() == Some(&activity))
                {
                    self.begin_stop_inner(Some(handoff), StopReason::Handoff);
                }
                let _ = reply.send(activity);
            }
            WorkerRequest::CheckedSend {
                generation,
                command: WorkerCommand::Send(input),
                reply,
            } => {
                // A permission request can arrive after the owner last saw a
                // ready state. Drain provider events before admitting the write.
                if self.controller.can_poll() {
                    self.poll(Duration::ZERO);
                }
                let state = *self.controller.state();
                let result = if generation != self.controller.generation() {
                    Err(ControllerError::StaleGeneration)
                } else if input.intent == SendIntent::QueueNext {
                    Err(AdapterError::unsupported("Queueing a message for the next turn").into())
                } else if !matches!(
                    state,
                    EngineState::Ready { waiting: false, root_running, .. }
                        if root_running == (input.intent == SendIntent::SteerCurrent)
                ) {
                    Err(ControllerError::NotReady(state))
                } else {
                    if input.intent==SendIntent::NewTurn {self.checkpoints.before();}
                    self.controller.send(input)
                };
                let _ = reply.send(result);
                self.publish_state();
            }
            WorkerRequest::CheckedSend { .. } => {
                unreachable!("only Send is dispatched as a checked write")
            }
        }
    }

    fn dispatch(&mut self, command: WorkerCommand) {
        let result = match command {
            WorkerCommand::Start(spec) => self.controller.start(spec),
            WorkerCommand::Send(input) => match self.controller.send(input) {
                Ok(receipt) => {
                    self.publish(WorkerEvent::Receipt(receipt));
                    Ok(())
                }
                Err(error) => Err(error),
            },
            WorkerCommand::AnswerApproval {
                meta,
                request_id,
                decision,
            } => {
                let outcome = if decision == ApprovalDecision::Cancel {
                    RequestOutcome::Cancelled
                } else {
                    RequestOutcome::Answered
                };
                let result = self
                    .controller
                    .answer_approval(&meta, &request_id, decision);
                self.publish_answer(meta, request_id, &result, outcome, true);
                result
            }
            WorkerCommand::AnswerQuestion {
                meta,
                request_id,
                answers,
            } => {
                let result = self.controller.answer_question(&meta, &request_id, answers.clone());
                // A transport can acknowledge later (DSH does this with a matching
                // tool result). The timeline still has to see the acknowledgement.
                if result.is_ok()
                    || matches!(&result, Err(ControllerError::Adapter(e)) if e.code == "delivery_unknown")
                {
                    self.publish(WorkerEvent::QuestionSubmission(
                        meta.clone(),
                        request_id.clone(),
                        answers,
                    ));
                }
                self.publish_answer(meta, request_id, &result, RequestOutcome::Answered, true);
                result
            }
            WorkerCommand::CancelQuestion { meta, request_id } => {
                let result = self.controller.cancel_question(&meta, &request_id);
                self.publish_answer(meta, request_id, &result, RequestOutcome::Cancelled, false);
                result
            }
            WorkerCommand::Stop => {
                self.begin_stop_inner(None, StopReason::User);
                return;
            }
            WorkerCommand::Switch(target) => self.controller.set_mode(target),
            WorkerCommand::Shutdown => {
                self.close();
                return;
            }
            WorkerCommand::Poll => {
                self.poll(POLL_WAIT);
                return;
            }
        };
        if let Err(error) = result
            && !matches!(&error, ControllerError::Adapter(adapter) if adapter.code == super::codex::DELIVERY_UNKNOWN)
        {
            self.publish(WorkerEvent::Error(error));
        }
        self.publish_state();
        // A busy command queue must still let the provider's events through.
        if !self.closing && self.controller.can_poll() {
            self.poll(Duration::ZERO);
        }
    }

    fn publish_answer(
        &mut self,
        meta: EventMeta,
        request_id: String,
        result: &Result<(), ControllerError>,
        outcome: RequestOutcome,
        uncertain_on_error: bool,
    ) {
        match result {
            Ok(()) => self.publish_resolution(meta, request_id, outcome),
            Err(ControllerError::Adapter(error)) if meta.provider == ProviderId::Codex => {
                if !super::codex::answer_was_not_written(error) {
                    self.publish_resolution(meta, request_id, RequestOutcome::DeliveryUnknown);
                }
            }
            Err(ControllerError::Adapter(error)) if meta.provider == ProviderId::Antigravity => {
                if !super::antigravity::answer_was_not_written(error) {
                    self.publish_resolution(meta, request_id, RequestOutcome::DeliveryUnknown);
                }
            }
            Err(ControllerError::Adapter(_)) if uncertain_on_error => {
                self.publish_resolution(meta, request_id, RequestOutcome::DeliveryUnknown)
            }
            _ => {}
        }
    }

    fn publish_resolution(&mut self, meta: EventMeta, request_id: String, outcome: RequestOutcome) {
        // This update belongs to the original request and retains its source identity.
        // It does not consume a sequence number from the adapter's event stream.
        self.publish(WorkerEvent::Envelope(EventEnvelope {
            meta,
            event: ConversationEvent::RequestResolved {
                request_id,
                outcome,
            },
        }));
    }

    fn wait_for_command(&mut self, timeout: Duration) {
        match self.commands.recv_timeout(timeout) {
            Ok(command) => self.dispatch_request(command),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => self.close(),
        }
    }

    fn poll(&mut self, timeout: Duration) -> bool {
        match self.controller.poll(timeout) {
            Ok(envelopes) => {
                let had_events = !envelopes.is_empty();
                for envelope in envelopes {
                    if matches!(envelope.event, ConversationEvent::Ready) {
                        self.timed_out = None;
                        if let Some(facts) = self.controller.restore_facts() {
                            self.publish(WorkerEvent::Facts(facts, self.controller.codex_rollout()));
                        }
                    }
                    self.publish(WorkerEvent::Envelope(envelope));
                }
                self.publish_state();
                had_events
            }
            Err(error) => {
                self.publish(WorkerEvent::Error(error));
                self.begin_stop();
                false
            }
        }
    }

    fn begin_stop(&mut self) {
        self.begin_stop_inner(None, StopReason::Failure);
    }

    fn begin_stop_inner(&mut self, handoff: Option<WorkerDrain>, reason: StopReason) {
        if *self.controller.state() == EngineState::Stopped {
            if let Some(handoff) = handoff {
                let _ = handoff.sealed.send(Ok(()));
            }
            return;
        }
        if self.stop.is_some() {
            return;
        }
        let pending = self.controller.pending_requests();
        let idle_close = reason == StopReason::Close
            && pending.is_empty()
            && matches!(self.controller.state(), EngineState::Ready {
                idle: true, root_running: false, waiting: false, background_tasks: 0
            });
        let mut adapter = match self.controller.stop() {
            Ok(adapter) => adapter,
            Err(error) => {
                self.publish(WorkerEvent::Error(error));
                return;
            }
        };
        for (request_id, meta) in pending {
            self.publish_resolution(meta, request_id, RequestOutcome::Expired);
        }
        self.publish_state();

        let (completion_tx, completion) = mpsc::channel();
        let deadline = Instant::now() + STOP_TIMEOUT;
        let (drained, pending_drain, unblock) = match handoff {
            Some(WorkerDrain {
                sealed,
                release,
                unblock,
            }) => {
                let (events, receive) = mpsc::channel();
                (
                    Some((events, release)),
                    Some((receive, sealed)),
                    Some(unblock),
                )
            }
            None => (None, None, None),
        };
        // Only the adapter is moved. The worker remains the sole owner of session state.
        let card = Arc::clone(&self.card);
        let cleanup = thread::Builder::new()
            .name("matou-conversation-stop".into())
            .spawn(move || {
                let interrupt = if idle_close {
                    adapter.interrupt_before_close()
                } else {
                    adapter.interrupt()
                };
                // Use terminal frames already available from the provider.
                // The local exit still uses the existing shutdown confirmation.
                let provider_events = (reason == StopReason::User).then(|| adapter.poll(Duration::ZERO));
                if let Some((events, release)) = drained {
                    let batch = adapter.poll(Duration::ZERO);
                    let _ = events.send(batch);
                    let _ =
                        release.recv_timeout(deadline.saturating_duration_since(Instant::now()));
                }
                let shutdown = adapter.shutdown();
                let _ = completion_tx.send(StopResult {
                    adapter,
                    interrupt,
                    shutdown,
                    provider_events,
                    finished: Instant::now(),
                    _card: card,
                });
            });
        match cleanup {
            Ok(_) => {
                self.stop = Some(PendingStop {
                    completion,
                    pending_drain,
                    unblock,
                    deadline,
                    timed_out: false,
                });
            }
            Err(error) => {
                self.controller.miss_stop_deadline();
                self.publish_state();
                let error = ControllerError::WorkerStartFailed(error.to_string());
                if self.closing {
                    self.close_error = Some(error.clone());
                }
                self.publish(WorkerEvent::Error(error));
            }
        }
    }

    fn advance_stop(&mut self, wait: bool) {
        let drained = self.stop.as_mut().and_then(|stop| {
            let (receive, _) = stop.pending_drain.as_ref()?;
            let batch = match receive.try_recv() {
                Ok(batch) => batch.map_err(ControllerError::from),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err(ControllerError::WorkerGone),
            };
            let (_, sealed) = stop.pending_drain.take().unwrap();
            Some((batch, sealed))
        });
        if let Some((batch, sealed)) = drained {
            let result = batch.map(|events| {
                for envelope in self.controller.accept_stopping_events(events) {
                    self.publish(WorkerEvent::Envelope(envelope));
                }
            });
            let _ = sealed.send(result);
        }
        let Some(stop) = &mut self.stop else {
            return;
        };
        let remaining = stop.deadline.saturating_duration_since(Instant::now());
        let result = stop
            .completion
            .recv_timeout(if wait { remaining } else { Duration::ZERO });
        let provider_unconfirmed = self.controller.provider() == ProviderId::Antigravity
            && matches!(&result, Ok(result) if matches!(&result.interrupt,
                Err(error) if error.code == "stop_unconfirmed"));
        let timed_out = provider_unconfirmed
            || match &result {
                Ok(result) => result.finished > stop.deadline || result.shutdown.is_err(),
                Err(mpsc::RecvTimeoutError::Disconnected) => true,
                Err(mpsc::RecvTimeoutError::Timeout) => Instant::now() >= stop.deadline,
            };
        let deadline_missed_now = timed_out && !stop.timed_out;
        stop.timed_out |= timed_out;
        let stopped_before_deadline = !stop.timed_out;
        if deadline_missed_now {
            self.controller.miss_stop_deadline();
            self.publish_state();
        }
        match result {
            Ok(result) => {
                self.stop = None;
                let confirmed_user_stop = stopped_before_deadline
                    && result.interrupt.is_ok()
                    && matches!(&result.provider_events, Some(Ok(_)));
                if let Some(Ok(events)) = result.provider_events {
                    for envelope in self.controller.accept_stopping_events(events) {
                        self.publish(WorkerEvent::Envelope(envelope));
                    }
                }
                if self.closing {
                    // A failed interrupt (e.g. an already disconnected peer)
                    // is still published below, but is not a failed local reap.
                    if let Err(error) = &result.interrupt {
                        eprintln!("[conversation.close] interrupt: {}", error.code);
                    }
                    self.close_error = match (&result.shutdown, &result.interrupt) {
                        (Err(error), _) => Some(error.clone().into()),
                        (_, Err(error)) if provider_unconfirmed => Some(error.clone().into()),
                        _ if !stopped_before_deadline => {
                            Some(ControllerError::NotReady(EngineState::StopUnconfirmed))
                        }
                        _ => None,
                    };
                }
                self.controller.restore_adapter(result.adapter);
                if result.shutdown.is_ok() && !provider_unconfirmed {
                    self.controller.confirm_stop();
                    if confirmed_user_stop
                        && let Some(envelope) = self.controller.take_confirmed_local_stop()
                    {
                        self.publish(WorkerEvent::Envelope(envelope));
                    }
                    self.publish_state();
                }
                for error in [result.interrupt, result.shutdown]
                    .into_iter()
                    .filter_map(Result::err)
                {
                    self.publish(WorkerEvent::Error(error.into()));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => self.stop = None,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }

    fn close(&mut self) {
        self.closing = true;
        self.begin_stop_inner(None, StopReason::Close);
    }

    fn command_wait(&self) -> Duration {
        match &self.stop {
            Some(stop) if !stop.timed_out => {
                POLL_WAIT.min(stop.deadline.saturating_duration_since(Instant::now()))
            }
            _ => POLL_WAIT,
        }
    }

    fn publish_discovery(&mut self, retry: bool) {
        let Some(generation) = self.discovering else {
            return;
        };
        if generation != self.controller.generation() {
            self.discovering = None;
            *self.discovery.lock().unwrap() = None;
            return;
        }
        let next = self.controller.discovery(retry).map(|s| (generation, s));
        *self.discovery.lock().unwrap() = next;
    }

    fn publish_state(&mut self) {
        self.publish_discovery(false);
        let model = self.controller.model_options();
        let reasoning = model
            .as_ref()
            .and_then(|_| self.controller.reasoning_options());
        let permission = self.controller.permission_fact();
        let material_scope = self.controller.material_scope();
        let workspace = material_scope.as_ref().and_then(|_| self.controller.workspace_input());
        *self.models.lock().unwrap() = MenuSnapshot {
            compact: self.controller.supports_compact(),
            steer: self.controller.supports_steer(),
            feedback_ready: self.controller.feedback_ready(),
            review_ready: self.controller.review_ready(),
            codex_plan_change: self.controller.codex_plan_change(),
            codex_profiles: self.controller.codex_profiles().to_vec(),
            codex_goal: self.controller.codex_goal().cloned(),
            permission_source: permission.and_then(|_| self.controller.permission_source()),
            permission,
            model,
            reasoning,
            speed: self.controller.speed_options(),
            material_scope,
            workspace,
        };
        // A waiter may read the menu immediately after completion.
        if !self.model_readers.is_empty() && !self.controller.model_read_pending() {
            for done in self.model_readers.drain(..) {
                let _ = done.send(());
            }
        }
        if self.controller.provider() == ProviderId::Antigravity {
            use crate::protocol::OperationOutcome::{Accepted, Unknown};
            if let Some(pending) = &self.material {
                if let Some(result) = self.controller.material_result(&pending.op) {
                    let _ = pending.reply.send(result);
                    self.material = None;
                } else if Instant::now() >= pending.deadline {
                    let _ = pending.reply.send(Unknown);
                    // One bounded, non-blocking ticket. TurnEnded alone proves
                    // nothing. The adapter owns the exact native callback.
                    self.timed_out = self.material.take();
                }
            } else if let Some(late) = &self.timed_out
                && let Some(result) = self.controller.material_result(&late.op)
            {
                if result == Accepted {
                    let _ = late.reply.send(Accepted);
                }
                self.timed_out = None;
            }
        }
        if let Some(readback) = &self.readback {
            let result = self.controller.model_result(&readback.op);
            if result.is_some() || Instant::now() >= readback.deadline {
                use crate::protocol::OperationOutcome::{Accepted, Unknown};
                let fallback = match readback.op.action() {
                    super::CheckedAction::CodexCompact => Accepted,
                    _ => Unknown,
                };
                let _ = readback.reply.send(result.unwrap_or(fallback));
                self.readback = None;
            }
        }
        let state = *self.controller.state();
        if self.published_state != Some(state) {
            self.published_state = Some(state);
            self.publish(WorkerEvent::State(state));
        }
    }

    fn publish(&mut self, event: WorkerEvent) {
        if let WorkerEvent::Envelope(envelope) = &event
            && let ConversationEvent::TurnEnded{turn_id,reason,..} = &envelope.event
        {
            self.checkpoints.after(turn_id,*reason==super::TurnEndReason::Completed);
        }
        if let WorkerEvent::Envelope(envelope) = &event
            && let Some(images) = self.controller.take_message_images(envelope)
        {
            self.send_event(WorkerEvent::SentImages(envelope.meta.clone(), images));
        }
        self.send_event(event);
    }

    fn send_event(&mut self, event: WorkerEvent) {
        // Retirement drops the event receiver. Drain accepted commands through
        // the queued Shutdown rather than treating that drop as an early close.
        if self.events.send(event).is_err() && !self.shutdown.requested() {
            self.closing = true;
        }
    }
}

pub(crate) struct SwitchDrain {
    pub(crate) drained: Receiver<Result<(), ControllerError>>,
    pub(crate) close: Arc<Sender<()>>,
}

struct WorkerDrain {
    unblock: std::sync::Weak<Sender<()>>,
    sealed: Sender<Result<(), ControllerError>>,
    release: Receiver<()>,
}

struct PendingStop {
    unblock: Option<std::sync::Weak<Sender<()>>>,
    completion: Receiver<StopResult>,
    pending_drain: Option<(
        Receiver<Result<Vec<EventEnvelope>, AdapterError>>,
        Sender<Result<(), ControllerError>>,
    )>,
    deadline: Instant,
    timed_out: bool,
}

struct StopResult {
    adapter: Box<dyn Adapter>,
    interrupt: Result<(), AdapterError>,
    shutdown: Result<(), AdapterError>,
    provider_events: Option<Result<Vec<EventEnvelope>, AdapterError>>,
    finished: Instant,
    _card: Arc<CardOwner>,
}

static ACTIVE_CARDS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

struct CardOwner(String);

impl CardOwner {
    fn claim(card_id: &str) -> Option<Self> {
        let cards = ACTIVE_CARDS.get_or_init(Mutex::default);
        cards
            .lock()
            .unwrap()
            .insert(card_id.to_owned())
            .then(|| Self(card_id.to_owned()))
    }
}

impl Drop for CardOwner {
    fn drop(&mut self) {
        ACTIVE_CARDS.get().unwrap().lock().unwrap().remove(&self.0);
    }
}

#[cfg(test)]
mod checked_send_tests {
    use super::*;
    use crate::conversation::{
        ApprovalOption, ApprovalOptionKind, SendDestination, fake::FakeAdapter,
    };

    fn quit_worker(id: &str, fail: bool) -> (WorkerHandle, Receiver<WorkerEvent>) {
        let fake = FakeAdapter::scripted(vec![]).switch_fault(false, Duration::ZERO, fail);
        let (worker, events) =
            ConversationWorker::spawn(id.into(), ProviderId::Codex, Box::new(fake));
        worker
            .send_command(WorkerCommand::Start(StartSpec {
                provider: ProviderId::Codex,
                card_id: id.into(),
                generation: 0,
                cwd: std::env::current_dir().unwrap(),
            }))
            .unwrap();
        while !matches!(
            events.recv_timeout(Duration::from_secs(2)).unwrap(),
            WorkerEvent::State(EngineState::Ready { .. })
        ) {}
        (worker, events)
    }

    #[test]
    fn path_probe_waits_for_first_busy_turn_then_reports_unsupported() {
        let id = "busy-path-probe";
        let fake = FakeAdapter::scripted(vec![]);
        let inject = fake.event_sender();
        let (worker, events) =
            ConversationWorker::spawn(id.into(), ProviderId::Codex, Box::new(fake));
        worker
            .send_command(WorkerCommand::Start(StartSpec {
                provider: ProviderId::Codex,
                card_id: id.into(),
                generation: 0,
                cwd: std::env::current_dir().unwrap(),
            }))
            .unwrap();
        let wait = Duration::from_secs(2);
        let meta = loop {
            if let WorkerEvent::Envelope(EventEnvelope {
                meta,
                event: ConversationEvent::Ready,
            }) = events.recv_timeout(wait).unwrap()
            {
                break meta;
            }
        };
        let emit = |sequence, event| {
            inject
                .send(EventEnvelope {
                    meta: EventMeta {
                        sequence,
                        ..meta.clone()
                    },
                    event,
                })
                .unwrap()
        };
        emit(
            100,
            ConversationEvent::TurnStarted {
                turn_id: "busy".into(),
            },
        );
        while !matches!(
            events.recv_timeout(wait).unwrap(),
            WorkerEvent::State(EngineState::Ready {
                root_running: true,
                ..
            })
        ) {}
        let rx = worker.probe_paths(meta.generation, "offline".into());
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        emit(
            101,
            ConversationEvent::TurnEnded {
                detail: None,
                turn_id: "busy".into(),
                reason: crate::conversation::TurnEndReason::Completed,
            },
        );
        assert!(rx.recv_timeout(wait).unwrap().is_none());
        worker.shutdown().unwrap();
    }

    #[test]
    fn quit_worker_releases_pending_handoff_without_owner_polling() {
        let (worker, _events) = quit_worker("quit-held-drain", false);
        let (reply, drain) = worker.preflight_stop(None, true).unwrap();
        reply.recv_timeout(Duration::from_secs(2)).unwrap();
        let drain = drain.unwrap();
        drain
            .drained
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        let start = Instant::now();
        worker.shutdown().unwrap();
        assert!(
            start.elapsed() < STOP_TIMEOUT / 2,
            "shutdown waited for owner drain"
        );
        drop(drain);
        worker.shutdown().unwrap();
    }

    #[test]
    fn quit_worker_returns_provider_shutdown_error() {
        let (worker, _events) = quit_worker("quit-failed", true);
        let first = worker.shutdown();
        assert_eq!(worker.shutdown(), first);
        assert!(
            matches!(first, Err(ControllerError::Adapter(error)) if error.code == "fake_stop_unconfirmed")
        );
    }

    #[cfg(unix)]
    #[test]
    fn force_reclaim_bypasses_cached_shutdown_error_and_join_mutex() {
        use super::super::session_process::SessionProcess;
        use std::process::Command;
        let (worker, _events) = quit_worker("force-after-failure", true);
        let mut child = SessionProcess::spawn(Command::new("/bin/sh").args(["-c", "exec sleep 60"])).unwrap();
        child.register_reclaim(&worker.shutdown).unwrap();
        let first = worker.shutdown();
        assert!(first.is_err());
        // Simulates another caller blocked inside WorkerJoin::join. Reclaim
        // must not consult that mutex or retry the provider shutdown.
        let joining = worker.thread.0.lock().unwrap();
        worker.force_reclaim().unwrap();
        assert!(!worker.can_abandon_remote());
        drop(joining);
        worker.force_reclaim().unwrap();
        assert_eq!(worker.shutdown(), first);
        // Independent waitpid may already have reaped it.
        let _ = child.terminate();
    }

    #[test]
    fn force_reclaim_remote_abandon_gate_requires_disconnected_unconfirmed_result() {
        let (worker, _events) = quit_worker("force-remote-stop", true);
        let disconnected = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        worker.shutdown.1.register_remote({
            let disconnected = disconnected.clone();
            move || {
                disconnected.store(true, std::sync::atomic::Ordering::Release);
                Ok(())
            }
        }, {
            let stopped = stopped.clone();
            move || Ok(stopped.load(std::sync::atomic::Ordering::Acquire))
        }).unwrap();
        let cached = worker.shutdown();
        assert!(!worker.can_abandon_remote());
        assert!(worker.force_reclaim().is_err());
        assert!(disconnected.load(std::sync::atomic::Ordering::Acquire));
        assert!(worker.can_abandon_remote());
        stopped.store(true, std::sync::atomic::Ordering::Release);
        worker.force_reclaim().unwrap();
        assert!(!worker.can_abandon_remote());
        assert_eq!(worker.shutdown(), cached);
    }

    #[test]
    fn force_reclaim_never_claims_success_without_resource_or_exit_evidence() {
        let (worker, _events) = quit_worker("force-no-resource", true);
        assert!(worker.shutdown().is_err());
        assert!(worker.force_reclaim().is_err());
        assert!(!worker.can_abandon_remote());
    }

    #[test]
    fn quit_worker_duplicate_claim_keeps_spawn_error() {
        let (live, _events) = quit_worker("quit-duplicate", false);
        let (duplicate, _) = ConversationWorker::spawn(
            "quit-duplicate".into(),
            ProviderId::Codex,
            Box::new(FakeAdapter::scripted(vec![])),
        );
        live.shutdown().unwrap();
        assert_eq!(duplicate.shutdown(), Err(ControllerError::CardAlreadyOwned));
        assert_eq!(duplicate.shutdown(), Err(ControllerError::CardAlreadyOwned));
    }

    #[cfg(unix)]
    #[test]
    fn quit_worker_interrupts_silent_initialize() {
        use crate::conversation::{
            antigravity::AntigravityAdapter,
            claude::{ClaudeAdapter, ClaudeLaunch},
            codex::{CodexAdapter, CodexLaunch},
            dsh::{DshAdapter, DshLaunch},
        };
        for provider in [
            ProviderId::Claude,
            ProviderId::Codex,
            ProviderId::Antigravity,
            ProviderId::Dsh,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let spec = StartSpec {
                provider,
                card_id: format!("quit-silent-{provider:?}"),
                generation: 0,
                cwd: dir.path().to_owned(),
            };
            let waiting = dir.path().join("waiting");
            let script = "read -r line; : > \"$0\"; read -r more";
            let args = vec!["-c".into(), script.into(), waiting.clone().into_os_string()];
            let timeout = Duration::from_secs(4);
            let adapter: Box<dyn Adapter> = match provider {
                ProviderId::Claude => {
                    let launch = ClaudeLaunch {
                        executable: "/bin/sh".into(),
                        args,
                        inherit_env: false,
                        env: Default::default(),
                    };
                    Box::new(
                        ClaudeAdapter::new(launch, spec.clone()).with_timeouts(timeout, timeout),
                    )
                }
                ProviderId::Codex => {
                    let launch = CodexLaunch {
                        executable: "/bin/sh".into(),
                        args,
                        inherit_env: false,
                        env: Default::default(),
                        ..Default::default()
                    };
                    Box::new(
                        CodexAdapter::new(launch, spec.clone()).with_timeouts(timeout, timeout),
                    )
                }
                ProviderId::Antigravity => {
                    let launch = agent_client_protocol::AcpAgent::from_args([
                        "/bin/sh",
                        "-c",
                        script,
                        waiting.to_str().unwrap(),
                    ])
                    .unwrap();
                    Box::new(
                        AntigravityAdapter::new(launch, spec.clone()).with_startup_timeout(timeout),
                    )
                }
                ProviderId::Dsh => {
                    let mut launch = DshLaunch::new("/bin/sh", args);
                    launch.inherit_env = false;
                    Box::new(DshAdapter::new(launch, spec.clone()).with_timeouts(timeout, timeout))
                }
            };
            let (worker, _events) =
                ConversationWorker::spawn(spec.card_id.clone(), provider, adapter);
            worker.send_command(WorkerCommand::Start(spec)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !waiting.exists() {
                assert!(Instant::now() < deadline, "{provider:?} never initialized");
                thread::sleep(Duration::from_millis(10));
            }
            let start = Instant::now();
            worker.shutdown().unwrap();
            assert!(start.elapsed() < Duration::from_secs(2), "{provider:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn quit_worker_interrupts_catalog_wait_and_completes_refresh() {
        use crate::conversation::codex::{CodexAdapter, CodexLaunch};
        let dir = tempfile::tempdir().unwrap();
        let spec = StartSpec {
            provider: ProviderId::Codex,
            card_id: "quit-models".into(),
            generation: 0,
            cwd: dir.path().to_owned(),
        };
        let script = r#"
            read -r init
            printf '%s\n' '{"id":1,"result":{"codexHome":"fixture","platformFamily":"unix","platformOs":"test","userAgent":"local"}}'
            read -r initialized
            read -r start
            printf '%s\n' '{"id":2,"result":{"thread":{"id":"test","turns":[]}}}'
            read -r request
            case "$request" in *model/list*) : > waiting;; esac
            read -r more
        "#;
        let launch = CodexLaunch {
            executable: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            inherit_env: false,
            env: Default::default(),
            ..Default::default()
        };
        let adapter = CodexAdapter::new(launch, spec.clone())
            .with_timeouts(Duration::from_secs(2), Duration::from_secs(4));
        let (worker, events) =
            ConversationWorker::spawn(spec.card_id.clone(), spec.provider, Box::new(adapter));
        worker.send_command(WorkerCommand::Start(spec)).unwrap();
        let generation = loop {
            if let WorkerEvent::Envelope(event) =
                events.recv_timeout(Duration::from_secs(2)).unwrap()
            {
                break event.meta.generation;
            }
        };
        let done = worker.refresh_models(generation);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !dir.path().join("waiting").exists() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let start = Instant::now();
        worker.shutdown().unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));
        done.try_recv().unwrap();
    }

    #[test]
    fn checked_send_matches_intent_to_live_turn_and_keeps_waiting_and_generation_guards() {
        let card_id = "checked-send-card";
        let fake = FakeAdapter::scripted(Vec::new());
        let calls = fake.calls();
        let inject = fake.event_sender();
        let (worker, events) =
            ConversationWorker::spawn(card_id.into(), ProviderId::Codex, Box::new(fake));
        worker
            .send_command(WorkerCommand::Start(StartSpec {
                provider: ProviderId::Codex,
                card_id: card_id.into(),
                generation: 0,
                cwd: std::env::current_dir().unwrap(),
            }))
            .unwrap();
        let meta = loop {
            if let WorkerEvent::Envelope(EventEnvelope {
                meta,
                event: ConversationEvent::Ready,
            }) = events.recv_timeout(Duration::from_secs(2)).unwrap()
            {
                break meta;
            }
        };
        let send = |generation, intent| {
            worker
                .send_checked(
                    generation,
                    SendInput {
                        text: "checked draft".into(),
                        attachments: Vec::new(),
                        intent,
                    },
                )
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
        };

        assert!(matches!(
            send(meta.generation, SendIntent::SteerCurrent),
            Err(ControllerError::NotReady(EngineState::Ready {
                root_running: false,
                ..
            }))
        ));
        assert_eq!(
            send(meta.generation, SendIntent::NewTurn)
                .unwrap()
                .destination,
            SendDestination::NewTurn
        );
        assert!(matches!(
            send(meta.generation, SendIntent::NewTurn),
            Err(ControllerError::NotReady(EngineState::Ready {
                root_running: true,
                ..
            }))
        ));
        assert_eq!(
            send(meta.generation, SendIntent::SteerCurrent)
                .unwrap()
                .destination,
            SendDestination::CurrentTurn
        );
        assert!(matches!(
            send(meta.generation, SendIntent::QueueNext),
            Err(ControllerError::Adapter(error)) if error.code == "unsupported"
        ));

        inject
            .send(EventEnvelope {
                meta: EventMeta {
                    sequence: 100,
                    ..meta.clone()
                },
                event: ConversationEvent::ApprovalRequested {
                    tool_id: None,
                    request_id: "pending".into(),
                    tool: "check".into(),
                    input: serde_json::Value::Null,
                    options: vec![ApprovalOption {
                        id: "allow".into(),
                        label: "Allow".into(),
                        kind: ApprovalOptionKind::Allow,
                    }],
                    supports_updated_input: false,
                },
            })
            .unwrap();
        assert!(matches!(
            send(meta.generation, SendIntent::SteerCurrent),
            Err(ControllerError::NotReady(EngineState::Ready {
                waiting: true,
                ..
            }))
        ));
        assert_eq!(
            send(meta.generation + 1, SendIntent::SteerCurrent),
            Err(ControllerError::StaleGeneration)
        );
        let log = calls.lock().unwrap();
        assert_eq!(
            log.sent
                .iter()
                .map(|input| input.intent)
                .collect::<Vec<_>>(),
            [SendIntent::NewTurn, SendIntent::SteerCurrent]
        );
    }
}
