use std::{
    collections::VecDeque,
    future::{Future, poll_fn},
    path::PathBuf,
    pin::pin,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client, Error as AcpError, JsonRpcMessage, UntypedMessage,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo, Responder,
        schema::{
            CLIENT_METHOD_NAMES, CancelNotification, ClientCapabilities, ContentBlock,
            ElicitationCapabilities, ElicitationFormCapabilities, Implementation,
            InitializeRequest, InitializeResponse, PromptRequest, PromptResponse,
            SessionNotification, SetSessionConfigOptionRequest, StopReason, TextContent,
        },
    },
};
use tokio::sync::oneshot;

use crate::conversation::{
    history::{ReplaySource, ResumeHistory},
    Adapter, AdapterError, ApprovalDecision, CheckedAction, CheckedOperation, CommandDescriptor,
    ConversationEvent, DispatchAck, EventEnvelope, EventMeta, ProviderId, QuestionAnswer,
    SendDestination, SendInput, SendIntent, SendReceipt, StartSpec,
};

use super::{
    ConfigOutcome,
    interactions::Interactions,
    protocol::{AcpDiagnostic, OpenKind, OpenedSession, open_session},
    session::{History, Session},
};

pub(super) mod compact;
mod builtins;
pub(super) use builtins::ServerBuild;
pub(super) mod usage;
pub(super) mod skills;
mod materials;
use materials::{MaterialPrompt, MaterialTicket};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_POLL_WAIT: Duration = Duration::from_millis(100);
const MAX_POLL_FRAMES: usize = 128;
const MAX_DIAGNOSTICS: usize = 64;

// Writer and generation change compete for the same one-shot right.
// Claiming it permits one SDK publication attempt, never proof of delivery.
struct ConfigTicket {
    mode: Option<ModeChange>,
    selection: Option<Selection>,
    writer_model_valid: OnceLock<Arc<AtomicBool>>,
    mode_selectable: bool,
    op_id: String,
    unclaimed: AtomicBool,
    native: OnceLock<String>,
    #[cfg(test)]
    claim_time: OnceLock<Instant>,
}

impl ConfigTicket {
    fn retains_model_grant(&self) -> bool {
        self.mode.as_ref().is_none_or(|mode| mode.original_model.is_some())
            && self.writer_model_valid.get().is_some_and(|valid| valid.load(Ordering::Acquire))
    }
}

// ACP can broadcast the same settings it returns in the reply. Only the
// correlated reply can settle a change. Unrelated broadcasts revoke it.
struct Selection {
    option: String,
    target: String,
    model: String,
    mode: Option<String>,
    notice: OnceLock<super::config::Settings>,
    reply: OnceLock<Option<super::config::Settings>>,
}

impl Selection {
    fn consistent(&self, settings: &super::config::Settings) -> bool {
        self.mode == settings.mode && (self.option == "model" || settings.model.current == self.model)
    }

    fn observe(&self, update: &serde_json::Value) -> bool {
        if update["sessionUpdate"] != "config_option_update" || self.mode.is_none() {
            return false;
        }
        let Some(settings) = super::config::Settings::parse(update) else { return false };
        self.consistent(&settings)
            && settings.option(&self.option).is_some_and(|v| v.current == self.target)
            && self.reply.get().is_none_or(|v| v.as_ref() == Some(&settings))
            && self.notice.set(settings).is_ok()
    }
}

// The SDK dispatches notifications on the same writer that claims the
// request. Never count frames queued before that claim or on a later run.
struct ModeChange {
    source: String,
    action: CheckedAction,
    target: &'static str,
    original_model: Option<String>,
    restore_settings: Option<ModeSettings>,
    requests_seen: u64,
    settled: AtomicBool,
    current: AtomicBool,
    config: AtomicBool,
}

// A mode-only frame need not repeat every option, but must never silently
// replace a setting that the restore gate is about to compare.
#[derive(Clone)]
struct ModeSettings {
    model: Option<String>,
    effort: Option<String>,
}

impl ModeSettings {
    fn consistent(&self, frame: &serde_json::Value) -> bool {
        let Some(options) = frame["configOptions"].as_array() else { return false };
        [("model", &self.model), ("thought_level", &self.effort)].into_iter().all(|(id, expected)| {
            let mut entries = options.iter().filter(|o| o["id"] == id);
            entries.next().is_none_or(|o| {
                entries.next().is_none() && expected.as_deref().is_none_or(|v| o["currentValue"] == v)
            })
        })
    }
}

impl ModeChange {
    fn preserves_model(&self, reported: Option<&super::config::Settings>) -> bool {
        match (self.original_model.as_deref(), reported) {
            (Some(before), Some(after)) => before == after.model.current,
            _ => true, // A mode-only update carries no model grant.
        }
    }

    fn observe(&self, update: &serde_json::Value) -> bool {
        match update["sessionUpdate"].as_str() {
            Some("current_mode_update") if update["currentModeId"] == self.target => {
                !self.current.swap(true, Ordering::AcqRel)
            }
            Some("config_option_update")
                if super::config::mode(update) == Some(self.target)
                    && self.restore_settings.as_ref().is_none_or(|s| s.consistent(update))
                    && self.preserves_model(super::config::Settings::parse(update).as_ref()) =>
            {
                !self.config.swap(true, Ordering::AcqRel)
            }
            _ => false,
        }
    }

    fn confirmed(&self) -> bool {
        self.current.load(Ordering::Acquire) && self.config.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub(super) struct InitialModeExpectation {
    target: Option<String>,
    seen_current: bool,
    seen_config: bool,
}

impl InitialModeExpectation {
    pub(super) fn arm(&mut self, target: &str) {
        self.target = Some(target.to_owned());
        self.seen_current = false;
        self.seen_config = false;
    }

    pub(super) fn observe(&mut self, update: &serde_json::Value) -> bool {
        let Some(target) = self.target.as_deref() else {
            return false;
        };
        let matched = match update["sessionUpdate"].as_str() {
            Some("current_mode_update")
                if !self.seen_current && update["currentModeId"] == target =>
            {
                self.seen_current = true;
                true
            }
            Some("config_option_update")
                if !self.seen_config
                    && super::config::confirmed_mode(update, false) == Some(target) =>
            {
                self.seen_config = true;
                true
            }
            _ => false,
        };
        if !matched || (self.seen_current && self.seen_config) {
            self.target = None;
        }
        matched
    }
}

pub(super) struct ConfigAttempt {
    ticket: Arc<ConfigTicket>,
    outcome: ConfigOutcome,
}

/// One synchronous adapter bound to one ACP process at a time.
pub struct AntigravityAdapter {
    launch: AcpAgentConfig,
    spec: StartSpec,
    shutdown_signal: crate::conversation::ShutdownSignal,
    startup_timeout: Duration,
    worker: Option<ConnectionThread>,
    last_generation: Option<u64>,
    session: Option<Session>,
    history: History,
    interactions: Interactions,
    diagnostics: VecDeque<AcpDiagnostic>,
    terminal_error: Option<AdapterError>,
    facts: Option<crate::conversation::restore::RestoreFacts>,
    restore_settings: Option<ModeSettings>,
    ready_pending: Option<EventEnvelope>,
    catalog_root: Option<PathBuf>,
    replay: Option<SyncSender<ResumeHistory>>,
    cancel: Option<CancelPhase>,
    buffered: Vec<EventEnvelope>,
    initial_selection: Option<(Option<String>, Option<String>)>,
    initial_mode: Option<String>,
    hot_sync: Option<Arc<dyn Fn(Option<&str>, Option<&str>) + Send + Sync>>,
    _transports: Option<Arc<dyn Send + Sync>>,
}

impl AntigravityAdapter {
    pub(in crate::conversation) const PROFILE: crate::conversation::provider::ProviderProfile =
        crate::conversation::provider::ProviderProfile::new(
            ProviderId::Antigravity,
            "antigravity",
            false,
            true,
            ("fixture-review", "运行示例审阅命令"),
            None,
            "Antigravity 当前的 ACP 接口不支持运行中补充，草稿可保留。",
            "Antigravity 当前的 ACP 接口不支持排队到下一回合。",
        );

    pub fn agy(spec: StartSpec) -> Result<Self, AdapterError> {
        let launch = AcpAgent::from_args(["agy", "acp"])
            .map_err(|error| failure("invalid_launch", error, false))?;
        Ok(Self::new(launch, spec))
    }

    pub fn new(launch: AcpAgent, spec: StartSpec) -> Self {
        Self {
            launch: launch.into_config(),
            spec,
            shutdown_signal: Default::default(),
            startup_timeout: STARTUP_TIMEOUT,
            worker: None,
            last_generation: None,
            session: None,
            history: History::default(),
            interactions: Interactions::default(),
            diagnostics: VecDeque::new(),
            terminal_error: None,
            facts: None,
            restore_settings: None,
            ready_pending: None,
            catalog_root: None,
            replay: None,
            cancel: None,
            buffered: Vec::new(),
            initial_selection: None,
            initial_mode: None,
            hot_sync: None,
            _transports: None,
        }
    }

    pub(crate) fn with_catalog(mut self, root: Option<PathBuf>) -> Self {
        self.catalog_root = root;
        self
    }

    pub(crate) fn with_transports(mut self, transports: Option<Arc<dyn Send + Sync>>) -> Self {
        self._transports = transports;
        self
    }

    pub(crate) fn with_hot_sync(
        mut self,
        hot_sync: Option<Arc<dyn Fn(Option<&str>, Option<&str>) + Send + Sync>>,
    ) -> Self {
        self.hot_sync = hot_sync;
        self
    }

    pub(crate) fn with_initial_selection(
        mut self,
        model: Option<String>,
        effort: Option<String>,
    ) -> Self {
        if model.is_some() || effort.is_some() {
            self.initial_selection = Some((model, effort));
        }
        self
    }

    pub(crate) fn with_initial_mode(mut self, mode: Option<String>) -> Self {
        self.initial_mode = mode;
        self
    }

    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    /// A reserved ID is only a correlation key. Unknown is never a retry signal.
    pub(crate) fn config_status(&self) -> Option<(&str, Option<&str>, ConfigOutcome)> {
        let session = self.session.as_ref()?;
        let attempt = session.config.as_ref()?;
        let outcome = if matches!(
            attempt.outcome,
            ConfigOutcome::Rejected | ConfigOutcome::NotSent
        ) {
            attempt.outcome.clone()
        } else if session.meta.generation != self.spec.generation
            || self.terminal_error.is_some()
            || session.revoked.load(Ordering::Acquire)
        {
            ConfigOutcome::Unknown
        } else {
            attempt.outcome.clone()
        };
        Some((
            &attempt.ticket.op_id,
            attempt.ticket.native.get().map(String::as_str),
            outcome,
        ))
    }

    pub fn take_diagnostics(&mut self) -> Vec<AcpDiagnostic> {
        self.diagnostics.drain(..).collect()
    }

    #[cfg(feature = "conversation-fake")]
    pub fn initialize_for_test(&mut self) -> Result<InitializeResponse, AdapterError> {
        self.initialize()
    }

    fn initialize(&mut self) -> Result<InitializeResponse, AdapterError> {
        self.ensure_disconnected()?;
        let launch = AcpAgent::new(self.launch.clone());
        let receiver = materials::gemini_receiver(&self.launch, self.catalog_root.as_deref());
        let timeout = self.startup_timeout;
        let (started, startup) = mpsc::sync_channel(1);
        let (events, received) = mpsc::channel();
        // A stop can immediately follow a prompt, before the bridge dequeues it.
        let (commands, incoming_commands) = async_channel::bounded(2);
        let (stop, shutdown) = oneshot::channel();
        let reclaim = self.shutdown_signal.clone();
        let thread = thread::Builder::new()
            .name("matou-antigravity-acp".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .map_err(|error| failure("worker_start", error, true))
                    .and_then(|runtime| {
                        runtime.block_on(run_connection(
                            launch,
                            receiver,
                            timeout,
                            started.clone(),
                            incoming_commands,
                            events.clone(),
                            shutdown,
                            reclaim,
                        ))
                    });
                if let Err(error) = result {
                    let _ = started.try_send(Err(error.clone()));
                    // The owner joins without polling again during shutdown.
                    // A failed job stop must reach it, not just the event queue.
                    if error.code == "stop_unconfirmed" {
                        let _ = events.send(WireEvent::Failed(error.clone()));
                        return Err(error);
                    }
                    let _ = events.send(WireEvent::Failed(error));
                }
                Ok(())
            })
            .map_err(|error| failure("worker_start", error, true))?;
        let initialized = receive_startup(
            &self.shutdown_signal,
            startup,
            timeout,
            "initialize_timeout",
        );
        let (initialized, image_receiver) = match initialized {
            Ok((response, receiver)) => (Ok(response), receiver),
            Err(error) => (Err(error), None),
        };
        let worker = ConnectionThread {
            builtins: self.catalog_root.as_ref().and_then(|_| ServerBuild::supported(initialized.as_ref().ok()?)),
            image_receiver,
            images: initialized
                .as_ref()
                .is_ok_and(|i| i.agent_capabilities.prompt_capabilities.image),
            requests_seen: 0,
            material: None,
            commands,
            events: received,
            stop: Some(stop),
            thread: Some(thread),
            generation: self.spec.generation,
        };
        self.finish_initialize(worker, initialized)
    }

    fn finish_initialize(
        &mut self,
        mut worker: ConnectionThread,
        initialized: Result<InitializeResponse, AdapterError>,
    ) -> Result<InitializeResponse, AdapterError> {
        if initialized.is_ok() {
            self.worker = Some(worker);
        } else {
            // Drop cannot report a failed process stop to the caller.
            worker.shutdown()?;
        }
        initialized
    }

    fn open(&mut self, id: Option<String>) -> Result<String, AdapterError> {
        self.ensure_disconnected()?;
        if self.spec.provider != ProviderId::Antigravity {
            return Err(failure(
                "wrong_identity",
                "ACP adapter requires an Antigravity card",
                false,
            ));
        }
        if !self.spec.cwd.is_absolute() {
            return Err(failure(
                "invalid_cwd",
                "ACP session requires an absolute workspace path",
                false,
            ));
        }
        if id.as_ref().is_some_and(|id| id.trim().is_empty()) {
            return Err(failure(
                "invalid_session_id",
                "ACP requires a non-empty session ID",
                false,
            ));
        }
        let resuming = id.is_some();
        // ACP resume reattaches without replay. Capture the journal before the
        // agent reopens it. Session/load already streams its own history.
        let history = self.replay.take().zip(self.catalog_root.as_ref()).zip(id.as_deref())
            .map(|((sender, root), id)| (sender, ReplaySource::antigravity(root, &self.spec.cwd, id)));
        let startup_code = if resuming {
            "recovery_failed"
        } else {
            "session_timeout"
        };
        self.initialize()?;
        let bypass_permissions = self
            .launch
            .arguments()
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions");
        let (reply, received) = mpsc::sync_channel(1);
        let result = self
            .queue(BridgeCommand::Open {
                cwd: self.spec.cwd.clone(),
                id,
                initial_selection: self.initial_selection.clone(),
                initial_mode: self.initial_mode.clone(),
                bypass_permissions,
                reply,
            })
            .and_then(|()| {
                receive_startup(
                    &self.shutdown_signal,
                    received,
                    self.startup_timeout,
                    startup_code,
                )
            });
        match result {
            Ok(opened) => {
                let id = opened.id.clone();
                use crate::protocol::{AgMode, PermissionFact::Antigravity};
                self.restore_settings = (resuming && opened.facts.permission == Some(Antigravity(AgMode::Default)))
                    .then(|| ModeSettings {
                        model: opened.facts.model.clone(),
                        effort: opened.facts.effort.clone(),
                    });
                self.facts = Some(opened.facts.clone());
                let resumed = opened.kind == OpenKind::Resume;
                let mut session = Session::new(
                    &self.spec,
                    opened,
                    std::mem::take(&mut self.history),
                );
                let ready = session.envelope(ConversationEvent::Ready);
                if resumed && let Some((sender, source)) = history {
                    let _ = sender.try_send((ready.meta.clone(), source));
                }
                self.session = Some(session);
                self.last_generation = Some(self.spec.generation);
                self.ready_pending = Some(ready);
                Ok(id)
            }
            Err(error) => {
                self.shutdown()?;
                Err(error)
            }
        }
    }

    fn publish_guarded(&self, text: String, command_revision: Option<u64>) -> Result<(), AdapterError> {
        self.publish_prompt(quote_goal(text),command_revision)
    }

    fn publish_prompt(&self,text:String,command_revision:Option<u64>)->Result<(),AdapterError>{
        let (published, receipt) = mpsc::sync_channel(1);
        let guard = PromptGuard {
            expires: Instant::now() + MAX_POLL_WAIT,
            command_revision,
            requests_seen: self.worker.as_ref().ok_or_else(stale_generation)?.requests_seen,
            published,
        };
        self.queue(BridgeCommand::Prompt(text, Some(guard)))?;
        receipt.recv_timeout(MAX_POLL_WAIT * 2).map_err(|error| match error {
            RecvTimeoutError::Disconnected => AdapterError::unsupported("ACP prompt invalidated"),
            RecvTimeoutError::Timeout => failure("prompt_unconfirmed", "ACP prompt publication unconfirmed", false),
        })
    }

    fn queue(&self, command: BridgeCommand) -> Result<(), AdapterError> {
        if let Some(error) = &self.terminal_error {
            return Err(error.clone());
        }
        let worker = self
            .worker
            .as_ref()
            .ok_or_else(|| worker_gone("ACP worker is disconnected"))?;
        if worker.generation != self.spec.generation {
            return Err(stale_generation());
        }
        worker
            .commands
            .try_send(command)
            .map_err(|error| match error {
                async_channel::TrySendError::Full(_) => {
                    failure("worker_busy", "ACP command queue is full", true)
                }
                async_channel::TrySendError::Closed(_) => worker_gone("ACP worker exited"),
            })
    }

    fn ensure_disconnected(&self) -> Result<(), AdapterError> {
        if self.worker.is_some() {
            return Err(failure(
                "already_running",
                "ACP is already connected",
                false,
            ));
        }
        Ok(())
    }

    fn validate_answer(&self, meta: &EventMeta) -> Result<(), AdapterError> {
        if meta.generation != self.spec.generation
            || self
                .worker
                .as_ref()
                .is_some_and(|worker| worker.generation != meta.generation)
        {
            return Err(stale_generation());
        }
        if meta.provider != self.spec.provider
            || meta.card_id != self.spec.card_id
            || self.session.as_ref().map(Session::id) != Some(meta.session_id.as_str())
        {
            return Err(failure(
                "wrong_identity",
                "ACP answer targets another session",
                false,
            ));
        }
        if self.cancel.is_some() {
            return Err(failure(
                "request_not_pending",
                "The ACP session is stopping",
                false,
            ));
        }
        if let Some(error) = &self.terminal_error {
            return Err(error.clone());
        }
        Ok(())
    }

    fn route(
        &mut self,
        message: WireEvent,
        envelopes: &mut Vec<EventEnvelope>,
    ) -> Result<(), AdapterError> {
        let mut events = Vec::new();
        match message {
            WireEvent::Failed(error) => return Err(error),
            WireEvent::ConfigNotSent(op_id) => {
                if let Some(attempt) = self.session.as_mut().and_then(|s| s.config.as_mut())
                    && attempt.ticket.op_id == op_id
                    && attempt.outcome == ConfigOutcome::Pending
                {
                    attempt.outcome = ConfigOutcome::NotSent;
                }
            }
            WireEvent::ConfigEvidence => {}
            WireEvent::ConfigReadback(id, outcome, models, reported_mode) => {
                if let Some(attempt) = self.session.as_mut().and_then(|s| s.config.as_mut())
                    && attempt.ticket.native.get() == Some(&id)
                    && attempt.outcome == ConfigOutcome::Pending
                {
                    let outcome = if attempt
                        .ticket
                        .mode
                        .as_ref()
                        .is_some_and(|m| !m.preserves_model(models.as_ref()))
                    {
                        ConfigOutcome::Unknown
                    } else {
                        outcome
                    };
                    let effective = matches!(outcome, ConfigOutcome::Effective(_));
                    let model_change = attempt.ticket.mode.is_none();
                    let keep_model = attempt.ticket.retains_model_grant();
                    attempt.outcome = outcome;
                    if model_change && attempt.outcome == ConfigOutcome::Unknown
                        && let Some(s) = &self.session {
                        s.revoked.store(true, Ordering::Release);
                    }
                    if effective
                        && let Some(session) = self.session.as_mut()
                        && !session.revoked.load(Ordering::Acquire)
                    {
                        // A fixed mode is still a confirmed permission boundary.
                        if model_change
                            && let Some(crate::protocol::PermissionFact::Antigravity(mode)) =
                                self.facts.as_ref().and_then(|f| f.permission)
                            && mode != crate::protocol::AgMode::BypassPermissions
                            && reported_mode.as_deref() != Some(mode.as_id())
                        {
                            session.revoked.store(true, Ordering::Release);
                            return Ok(());
                        }
                        session.source = format!("acp:readback:{}", uuid::Uuid::new_v4());
                        if model_change && let (Some(facts), Some(menu)) = (&mut self.facts, &models) {
                            facts.model = Some(menu.model.current.clone());
                            facts.effort = menu.effort.as_ref().map(|e| e.current.clone());
                            if let Some(sync) = &self.hot_sync {
                                sync(facts.model.as_deref(), facts.effort.as_deref());
                            }
                        }
                        session.settings = models.filter(|_| keep_model);
                    }
                }
            }
            WireEvent::Unmapped(message) => self.retain_diagnostic(message),
            WireEvent::MaterialNotSent => {
                if let Some(session) = &mut self.session {
                    session.prompt_pending = false;
                    session.active_goal(None);
                }
            }
            WireEvent::Request(message, responder) => {
                if let Some(worker) = &mut self.worker {
                    worker.requests_seen += 1;
                }
                if let Some(session) = &mut self.session {
                    session.settings = None;
                }
                if responder.cancellation().is_cancelled() {
                    let _ = responder.respond_with_error(AcpError::request_cancelled());
                    return Ok(());
                }
                let id = self
                    .session
                    .as_ref()
                    .filter(|session| session.is_opened())
                    .map(Session::id);
                match self
                    .interactions
                    .register(id, &message, responder, self.cancel.is_none())
                {
                    Ok(event) => match self.cancel {
                        None => events.push(event),
                        Some(CancelPhase::Sent) => self.interactions.cancel_for_stop(&mut events),
                        _ => {}
                    },
                    Err(error) => {
                        self.retain_diagnostic(message);
                        events.push(ConversationEvent::Error {
                            code: error.code,
                            message: error.message,
                            retryable: error.retryable,
                        });
                    }
                }
            }
            WireEvent::CancelSent if self.cancel == Some(CancelPhase::Requested) => {
                self.cancel = Some(CancelPhase::Sent);
                self.interactions.cancel_for_stop(&mut events);
            }
            WireEvent::CancelSent => {}
            WireEvent::Notification(message, revision) => {
                // The SDK cannot check the session until open has replied.
                // Reconcile earlier frames in wire order before authorizing
                // a default -> plan restore, never as evidence for the RPC.
                if let Some(session) = &self.session
                    && !session.is_opened() && changes_config(&message)
                    && message.params()["sessionId"].as_str().is_none_or(|s| s.is_empty() || s == session.id())
                    && let Some(settings) = &self.restore_settings
                {
                    let update = &message.params()["update"];
                    let consistent = match update["sessionUpdate"].as_str() {
                        Some("current_mode_update") => update["currentModeId"] == "default",
                        Some("config_option_update") => {
                            super::config::confirmed_mode(update, false) == Some("default") && settings.consistent(update)
                        }
                        _ => true,
                    };
                    if !consistent {
                        session.revoked.store(true, Ordering::Release);
                    }
                }
                let handled = self.session.as_mut().is_some_and(|session| {
                    if message.method() != "session/update"
                        || message
                            .params()
                            .get("sessionId")
                            .and_then(serde_json::Value::as_str)
                            != Some(session.id())
                    {
                        return false;
                    }
                    let update = &message.params()["update"];
                    if session.is_opened() && changes_config(&message) {
                        session.settings = None;
                        session.commands.clear();
                        session.discovery = std::sync::Arc::new(crate::protocol::Discovery::Unsupported);
                    }
                    if update["sessionUpdate"] == "available_commands_update" {
                        let builtins = self.worker.as_ref().and_then(|w| w.builtins).map(|b| (b, revision));
                        session.skills.announce(builtins.map(|(_, rev)| rev), update, &self.spec.cwd,
                            self.catalog_root.as_deref(), &self.launch);
                        return session.update_commands(update, builtins);
                    }
                    serde_json::from_value::<SessionNotification>(message.params().clone())
                        .is_ok_and(|notification| session.update(notification.update, &mut events))
                });
                if !handled {
                    self.retain_diagnostic(message);
                }
            }
            event => {
                if let Some(session) = &mut self.session {
                    match event {
                        WireEvent::Opened => session.opened(&mut events),
                        WireEvent::PromptStarted(text, positions) => session.begin_prompt(text, positions, &mut events),
                        WireEvent::PromptFinished(reason) => {
                            if self.cancel.is_some() && reason.is_err() {
                                self.cancel = Some(CancelPhase::Failed);
                            }
                            self.interactions.expire(true, &mut events);
                            session.finish_prompt(reason, &mut events, |id| {
                                crate::antigravity_catalog::Catalog::new(self.catalog_root.as_ref()?)
                                    .resume_file(&self.spec.cwd, id)
                            })
                        }
                        _ => unreachable!("non-session events handled above"),
                    }
                }
            }
        }
        if let Some(session) = &mut self.session {
            envelopes.extend(events.into_iter().map(|event| session.envelope(event)));
        }
        Ok(())
    }

    fn retain_diagnostic(&mut self, message: UntypedMessage) {
        if self.diagnostics.len() == MAX_DIAGNOSTICS {
            self.diagnostics.pop_front();
        }
        self.diagnostics.push_back(message.into());
    }
}

// Guarded prompts keep their draft until the ACP writer confirms that
// the mode was still current at publication. Never wait for model output.
struct PromptGuard {
    expires: Instant,
    requests_seen: u64,
    command_revision: Option<u64>,
    published: SyncSender<()>,
}

enum BridgeCommand {
    Open {
        cwd: PathBuf,
        id: Option<String>,
        initial_selection: Option<(Option<String>, Option<String>)>,
        initial_mode: Option<String>,
        bypass_permissions: bool,
        reply: SyncSender<Result<OpenedSession, AdapterError>>,
    },
    Configure {
        option_id: String,
        value: String,
        ticket: Arc<ConfigTicket>,
        expires: Instant,
    },
    Prompt(String, Option<PromptGuard>),
    Materials(MaterialPrompt),
    Cancel,
}

enum WireEvent {
    MaterialNotSent,
    ConfigNotSent(String),
    ConfigEvidence,
    ConfigReadback(
        String,
        ConfigOutcome,
        Option<super::config::Settings>,
        Option<String>,
    ),
    Notification(UntypedMessage, u64),
    Unmapped(UntypedMessage),
    Request(UntypedMessage, Responder),
    Opened,
    PromptStarted(String, Option<Vec<(String, usize)>>),
    PromptFinished(Result<PromptResult, AdapterError>),
    CancelSent,
    Failed(AdapterError),
}

struct ConnectionThread {
    builtins: Option<ServerBuild>,
    images: bool,
    image_receiver: Option<String>,
    requests_seen: u64,
    material: Option<Arc<MaterialTicket>>,
    commands: async_channel::Sender<BridgeCommand>,
    events: Receiver<WireEvent>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<Result<(), AdapterError>>>,
    generation: u64,
}

impl ConnectionThread {
    fn shutdown(&mut self) -> Result<(), AdapterError> {
        self.cancel_unclaimed_material();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| worker_gone("ACP worker panicked"))??;
        }
        Ok(())
    }

    fn receive(&self, wait: Duration) -> Result<WireEvent, RecvTimeoutError> {
        if wait.is_zero() {
            self.events.try_recv().map_err(|error| match error {
                TryRecvError::Empty => RecvTimeoutError::Timeout,
                TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
            })
        } else {
            self.events.recv_timeout(wait)
        }
    }
}

impl Drop for ConnectionThread {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn receive_startup<T>(
    shutdown: &crate::conversation::ShutdownSignal,
    reply: Receiver<Result<T, AdapterError>>,
    timeout: Duration,
    timeout_code: &str,
) -> Result<T, AdapterError> {
    let deadline = Instant::now() + timeout.saturating_add(MAX_POLL_WAIT);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(failure(
                timeout_code,
                "ACP startup response timed out",
                true,
            ));
        }
        match reply.recv_timeout(shutdown.wait_slice(remaining)?) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(worker_gone("ACP worker exited during startup"));
            }
        }
    }
}

async fn run_connection(
    launch: AcpAgent,
    receiver: Option<String>,
    timeout: Duration,
    started: SyncSender<Result<(InitializeResponse, Option<String>), AdapterError>>,
    commands: async_channel::Receiver<BridgeCommand>,
    events: Sender<WireEvent>,
    shutdown: oneshot::Receiver<()>,
    reclaim: crate::conversation::ShutdownSignal,
) -> Result<(), AdapterError> {
    // SDK dispatch can already have seen a revocation behind the adapter's
    // bounded poll batch. Check again on this same single-threaded writer.
    let valid = Arc::new(AtomicBool::new(false));
    let opened = Arc::new(OnceLock::<(String, Arc<AtomicBool>)>::new());
    let active_config = Arc::new(std::sync::Mutex::new(None::<Arc<ConfigTicket>>));
    let expected = active_config.clone();
    let initial_mode_expected = Arc::new(std::sync::Mutex::new(InitialModeExpectation::default()));
    let init_expected = initial_mode_expected.clone();
    let approval_session = opened.clone();
    let approval_ticket = active_config.clone();
    let notification_session = opened.clone();
    let notification_valid = valid.clone();
    let request_valid = valid.clone();
    // Count requests already seen by the SDK, including those beyond the poll batch.
    let requests_seen = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let request_count = requests_seen.clone();
    let command_revision = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let announcements = command_revision.clone();
    let notifications = events.clone();
    let requests = events.clone();
    let (launch, process) = process::spawn(launch.config()).map_err(worker_gone)?;
    process.register_reclaim(&reclaim).map_err(worker_gone)?;
    let (foreground, finished) = oneshot::channel();
    let protocol = Client
        .v1()
        .name("matou")
        .on_receive_notification(
            async move |message: UntypedMessage, _| {
                if changes_config(&message)
                    && let Some((id, revoked)) = notification_session.get()
                    && message.params()["sessionId"]
                        .as_str()
                        .is_none_or(|s| s.trim().is_empty() || s == id)
                {
                    let slot = expected.lock().unwrap();
                    let update = &message.params()["update"];
                    if message.params()["sessionId"] == *id
                        && slot.as_ref().is_some_and(|t| t.native.get().is_some()
                            && (t.mode.as_ref().is_some_and(|m| m.observe(update))
                                || t.selection.as_ref().is_some_and(|s| s.observe(update))))
                    {
                        let _ = notifications.send(WireEvent::ConfigEvidence);
                        return Ok(());
                    }
                    drop(slot);
                    if message.params()["sessionId"] == *id
                        && init_expected.lock().unwrap().observe(update)
                    {
                        return Ok(());
                    }
                    revoked.store(true, Ordering::Release);
                    notification_valid.store(false, Ordering::Release);
                }
                let revision = if message.method() == "session/update"
                    && message.params()["update"]["sessionUpdate"] == "available_commands_update"
                {
                    announcements.fetch_add(1, Ordering::AcqRel) + 1
                } else { 0 };
                let _ = notifications.send(WireEvent::Notification(message, revision));
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |message: UntypedMessage, responder, _| {
                if message.method() == CLIENT_METHOD_NAMES.session_request_permission
                    || message.method() == CLIENT_METHOD_NAMES.elicitation_create
                {
                    if approval_ticket.lock().unwrap().as_ref().is_some_and(|t| {
                        t.mode
                            .as_ref()
                            .is_some_and(|m| !m.settled.load(Ordering::Acquire))
                    }) && let Some((_, revoked)) = approval_session.get()
                    {
                        revoked.store(true, Ordering::Release);
                    }
                    request_count.fetch_add(1, Ordering::Release);
                    request_valid.store(false, Ordering::Release);
                    let _ = requests.send(WireEvent::Request(message, responder));
                    return Ok(());
                }
                let _ = requests.send(WireEvent::Unmapped(message));
                responder.respond_with_error(AcpError::method_not_found())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(launch, async move |connection| {
            // Dropping this sender starts the output-drain deadline.
            let _foreground = foreground;
            let mut shutdown = pin!(shutdown);
            let mut init = pin!(async {
                let response = initialize_agent(&connection, timeout).await?;
                let confirmed = materials::confirm_receiver(&connection, &response, receiver).await;
                Ok::<_, AdapterError>((response, confirmed))
            });
            let initialized = match poll_fn(|cx| {
                if shutdown.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(None);
                }
                init.as_mut().poll(cx).map(Some)
            })
            .await
            {
                None => return Ok(Ok(())),
                Some(Ok(initialized)) => initialized,
                Some(Err(error)) => {
                    // Let the process supervisor attach exit status and stderr.
                    if error.code == "worker_gone" {
                        return Ok(Err(error));
                    }
                    let _ = started.send(Err(error));
                    return Ok(Ok(()));
                }
            };
            let capabilities = initialized.0.agent_capabilities.clone();
            if started.send(Ok(initialized)).is_err() {
                return Ok(Ok(()));
            }

            let mut closed = pin!(connection.incoming_closed());
            let mut command_loop = pin!(async {
                let mut session_id = None;
                let grant_current = |id: &str, seen: u64| {
                    requests_seen.load(Ordering::Acquire) == seen
                        && opened.get().is_some_and(|(live, revoked)| {
                            live == id && !revoked.load(Ordering::Acquire)
                        })
                };
                while let Ok(command) = commands.recv().await {
                    match command {
                        BridgeCommand::Open {
                            cwd,
                            id,
                            initial_selection,
                            initial_mode,
                            bypass_permissions,
                            reply,
                        } => {
                            let output = events.clone();
                            let opening = valid.clone();
                            let identity = opened.clone();
                            let result = open_session(
                                &connection,
                                &capabilities,
                                cwd,
                                id,
                                initial_selection,
                                initial_mode,
                                bypass_permissions,
                                &initial_mode_expected,
                                timeout,
                                move |session| {
                                    let _ =
                                        identity.set((session.id.clone(), session.revoked.clone()));
                                    opening.store(true, Ordering::Release);
                                    let _ = output.send(WireEvent::Opened);
                                },
                            )
                            .await;
                            if let Ok(opened) = &result {
                                session_id = Some(opened.id.clone());
                            }
                            let _ = reply.send(result);
                        }
                        BridgeCommand::Configure {
                            option_id,
                            value,
                            ticket,
                            expires,
                        } => {
                            let result = match session_id.as_deref() {
                                Some(id)
                                    if Instant::now() < expires
                                        && match &ticket.mode {
                                            Some(mode) => grant_current(id, mode.requests_seen),
                                            None => valid.load(Ordering::Acquire),
                                        } =>
                                {
                                    let _ = ticket.writer_model_valid.set(valid.clone());
                                    // No yield between registration and SDK publication.
                                    *active_config.lock().unwrap() = Some(ticket.clone());
                                    queue_config(
                                        &connection,
                                        id,
                                        &option_id,
                                        &value,
                                        &events,
                                        &ticket,
                                        expires,
                                    )
                                }
                                _ => Err(AdapterError::unsupported("ACP expired configuration selection")),
                            };
                            if result.is_err() {
                                let _ = events.send(WireEvent::ConfigNotSent(ticket.op_id.clone()));
                            }
                        }
                        BridgeCommand::Cancel => {
                            let id = session_id
                                .as_ref()
                                .ok_or_else(|| worker_gone("ACP session is not open"))?;
                            connection
                                .send_notification(CancelNotification::new(id.clone()))
                                .map_err(worker_gone)?;
                            let _ = events.send(WireEvent::CancelSent);
                        }
                        BridgeCommand::Materials(prompt) => {
                            prompt.publish(
                                &connection,
                                session_id.as_deref(),
                                requests_seen.load(Ordering::Acquire),
                                &events,
                            )?;
                        }
                        BridgeCommand::Prompt(text, guard) => {
                            let id = session_id
                                .as_ref()
                                .ok_or_else(|| worker_gone("ACP session is not open"))?;
                            if let Some(g) = &guard
                                && (Instant::now() >= g.expires
                                    || g.command_revision.is_some_and(|r| command_revision.load(Ordering::Acquire) != r)
                                    || !grant_current(id, g.requests_seen))
                            {
                                continue;
                            }
                            queue_prompt(&connection, id, text, &events)?;
                            if let Some(g) = guard {
                                let _ = g.published.send(());
                            }
                        }
                    }
                }
                Ok(())
            });
            Ok(poll_fn(|cx| {
                if shutdown.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Ok(()));
                }
                if closed.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Err(worker_gone("ACP agent closed its output")));
                }
                command_loop.as_mut().poll(cx)
            })
            .await)
        });
    process.run(protocol, finished).await
}

// A command notification replaces slash commands alone. It can arrive
// immediately after session/new or any setting change.
fn changes_config(message: &UntypedMessage) -> bool {
    message.method() == "session/update"
        && matches!(
            message.params()["update"]["sessionUpdate"].as_str(),
            Some("config_option_update" | "current_mode_update")
        )
}

fn queue_config(
    connection: &ConnectionTo<Agent>,
    id: &str,
    option_id: &str,
    value: &str,
    events: &Sender<WireEvent>,
    ticket: &Arc<ConfigTicket>,
    expires: Instant,
) -> Result<(), AdapterError> {
    let request = SetSessionConfigOptionRequest::new(id.to_owned(), option_id.to_owned(), value)
        .to_untyped_message()
        .map_err(worker_gone)?;
    let prepared = connection.prepare_request(request);
    let native = prepared.id().to_string();
    let correlation = native.clone();
    let output = events.clone();
    let session = id.to_owned();
    if !ticket.unclaimed.swap(false, Ordering::AcqRel) {
        return Err(AdapterError::unsupported("ACP selection cancelled"));
    }
    // Preparation can outlast the deadline. Check at claim, before SDK publication.
    let claimed_at = Instant::now();
    #[cfg(test)]
    let claimed_at = ticket
        .claim_time
        .get()
        .copied()
        .unwrap_or(claimed_at)
        .max(claimed_at);
    if claimed_at >= expires {
        return Err(AdapterError::unsupported("ACP expired configuration selection"));
    }
    let is_mode = ticket.mode.is_some();
    let restore_settings = ticket.mode.as_ref().and_then(|mode| mode.restore_settings.clone());
    let ticket_mode_selectable = ticket.mode_selectable;
    let _ = ticket.native.set(native);
    let change = ticket.clone();
    prepared
        .on_receiving_result(async move |result| {
            let models = result.as_ref().ok().and_then(super::config::Settings::parse);
            let reported_mode = result
                .as_ref()
                .ok()
                .and_then(|r| super::config::confirmed_mode(r, is_mode || ticket_mode_selectable))
                .map(str::to_owned);
            let outcome = if is_mode {
                result
                    .ok()
                    .filter(|r| restore_settings.as_ref().is_none_or(|s| s.consistent(r)))
                    .filter(|r| r.get("sessionId").is_none_or(|id| id == &session))
                    .and_then(|_| reported_mode.clone().map(ConfigOutcome::Effective))
                    .unwrap_or(ConfigOutcome::Unknown)
            } else {
                let selection = change.selection.as_ref().expect("selection request");
                let outcome = config_response(result, &session, &selection.option);
                let confirmed = models.as_ref().filter(|menu| selection.consistent(menu)
                    && matches!(outcome, ConfigOutcome::Effective(_))
                    && selection.notice.get().is_none_or(|other| other == *menu));
                let _ = selection.reply.set(confirmed.cloned());
                if confirmed.is_none() && (selection.notice.get().is_some()
                    || matches!(outcome, ConfigOutcome::Effective(_))) {
                    ConfigOutcome::Unknown
                } else { outcome }
            };
            let _ = output.send(WireEvent::ConfigReadback(
                correlation,
                outcome,
                models,
                reported_mode,
            ));
            Ok(())
        })
        .map_err(worker_gone)?;
    Ok(())
}

fn config_response(result: Result<serde_json::Value, AcpError>, session: &str, option: &str) -> ConfigOutcome {
    use agent_client_protocol::ErrorCode;
    match result {
        Ok(response) if response.get("sessionId").is_none_or(|s| s == session) => {
            super::config::Settings::parse(&response)
                .and_then(|menu| menu.option(option).map(|v| ConfigOutcome::Effective(v.current.clone())))
                .unwrap_or(ConfigOutcome::Unknown)
        }
        Err(error)
            if matches!(
                error.code,
                ErrorCode::INVALID_PARAMS
                    | ErrorCode::METHOD_NOT_FOUND
                    | ErrorCode::INVALID_REQUEST
                    | ErrorCode::AUTH_REQUIRED
            ) =>
        {
            ConfigOutcome::Rejected
        }
        _ => ConfigOutcome::Unknown,
    }
}

pub(super) struct PromptResult {
    pub reason: StopReason,
    pub usage: Option<(u64, u64)>,
}

// The SDK hides optional usage behind an unstable feature. Read just those
// counters before decoding the standard response, on the same request callback.
fn prompt_result(
    result: Result<serde_json::Value, AcpError>,
    session: &str,
) -> Result<PromptResult, AdapterError> {
    let value = result.map_err(|e| failure("prompt_failed", e, false))?;
    if value.get("sessionId").is_some_and(|id| id != session) {
        return Err(failure("prompt_failed", "Unexpected ACP session", false));
    }
    let usage = super::super::events::token_counts(&value["usage"]);
    let response = serde_json::from_value::<PromptResponse>(value)
        .map_err(|e| failure("prompt_failed", e, false))?;
    Ok(PromptResult {
        reason: response.stop_reason,
        usage,
    })
}

// This client recognises a bare /goal anywhere, even inside a quoted history
// or a fenced code sample. Only the confirmed goal action may send that token
// unquoted. Preserve paths, punctuation and every original line break.
pub(in crate::conversation) fn quote_goal(text: String) -> String {
    if !text.contains("/goal") {
        return text;
    }
    let mut result = String::with_capacity(text.len());
    for word in text.split_inclusive(char::is_whitespace) {
        if word.trim_end() == "/goal" {
            result.push_str("`/goal`");
            result.push_str(&word["/goal".len()..]);
        } else {
            result.push_str(word);
        }
    }
    result
}

#[cfg(test)]
#[test]
fn acp_only_a_confirmed_action_can_start_a_goal() {
    let body = "引文 /goal\n~~~\n/goal  example /goal.txt /tmp/goal\n~~~";
    let quoted = quote_goal(body.into());
    assert_eq!(
        quoted,
        "引文 `/goal`\n~~~\n`/goal`  example /goal.txt /tmp/goal\n~~~"
    );
    assert_eq!(quote_goal(quoted.clone()), quoted);
}

fn queue_prompt(
    connection: &ConnectionTo<Agent>,
    id: &str,
    text: String,
    events: &Sender<WireEvent>,
) -> Result<(), AdapterError> {
    let request = PromptRequest::new(
        id.to_owned(),
        vec![ContentBlock::Text(TextContent::new(text.clone()))],
    )
    .to_untyped_message()
    .map_err(worker_gone)?;
    let session = id.to_owned();
    let output = events.clone();
    connection
        .prepare_request(request)
        .on_receiving_result(async move |result| {
            let reason = prompt_result(result, &session);
            let _ = output.send(WireEvent::PromptFinished(reason));
            Ok(())
        })
        .map_err(worker_gone)?;
    events
        .send(WireEvent::PromptStarted(text, None))
        .map_err(worker_gone)
}

async fn initialize_agent(
    connection: &ConnectionTo<Agent>,
    timeout: Duration,
) -> Result<InitializeResponse, AdapterError> {
    let request =
        InitializeRequest::new(ProtocolVersion::V1)
            .client_info(Implementation::new("matou", env!("CARGO_PKG_VERSION")))
            .client_capabilities(ClientCapabilities::new().elicitation(
                ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
            ));
    let response = tokio::time::timeout(timeout, connection.send_request(request).block_task())
        .await
        .map_err(|_| failure("initialize_timeout", "ACP initialization timed out", true))?
        .map_err(|error| {
            if connection.is_incoming_closed() {
                worker_gone(error)
            } else {
                failure("initialize_failed", error, false)
            }
        })?;
    if response.protocol_version != ProtocolVersion::V1 {
        return Err(failure(
            "protocol_version",
            format!("Expected ACP V1, received {:?}", response.protocol_version),
            false,
        ));
    }
    Ok(response)
}

impl Adapter for AntigravityAdapter {
    fn skill_text(&mut self,name:&str,ticket:&str)->Option<String> {
        self.preview_skill(name,ticket)
    }

    fn subscribe_resume_history(&mut self) -> Option<Receiver<ResumeHistory>> {
        self.catalog_root.as_ref()?;
        let (sender, receiver) = mpsc::sync_channel(1);
        self.replay = Some(sender);
        Some(receiver)
    }

    fn set_shutdown_signal(&mut self, signal: crate::conversation::ShutdownSignal) {
        self.shutdown_signal = signal;
    }

    fn restore_facts(&self) -> Option<crate::conversation::restore::RestoreFacts> {
        let mut facts = self.facts.clone()?;
        let session = self.session.as_ref()?;
        // The CLI can acknowledge the new model before broadcasting its
        // options. Replacing the ticket now would attribute that late notice
        // to the effort change. Require both before advancing a restoration.
        if let Some(selection) = session.config.as_ref().and_then(|a| a.ticket.selection.as_ref())
            && selection.notice.get()? != selection.reply.get()?.as_ref()?
        {
            return None;
        }
        if session.meta.generation != self.spec.generation
            || self.terminal_error.is_some()
            || session.revoked.load(Ordering::Acquire)
        {
            facts.permission = None;
        }
        Some(facts)
    }
    fn permission_fact(&self) -> Option<crate::protocol::PermissionFact> {
        let s = self.session.as_ref()?;
        let fact = self.facts.as_ref()?.permission?;
        if s.meta.generation != self.spec.generation
            || self.terminal_error.is_some()
            || s.revoked.load(Ordering::Acquire)
            || (!s.mode_selectable && fact.plan_change(ProviderId::Antigravity).is_some())
            || self.interactions.has_pending()
            || s.has_active_operations()
            || self.cancel.is_some()
            || s.config.as_ref().is_some_and(|a| {
                matches!(a.outcome, ConfigOutcome::Pending | ConfigOutcome::Unknown)
            })
        {
            return None;
        }
        Some(fact)
    }
    fn set_generation(&mut self, generation: u64) {
        if self.spec.generation != generation {
            self.buffered.clear();
            if let Some(worker) = &self.worker {
                worker.cancel_unclaimed_material();
            }
            if let Some(session) = &mut self.session {
                session.settings = None;
                if let Some(attempt) = &mut session.config
                    && attempt.ticket.unclaimed.swap(false, Ordering::AcqRel)
                {
                    attempt.outcome = ConfigOutcome::NotSent;
                }
            }
            self.spec.generation = generation;
        }
    }

    fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError> {
        self.ensure_disconnected()?;
        self.spec = spec;
        self.open(None)
    }

    fn resume(&mut self, session_id: String) -> Result<String, AdapterError> {
        self.ensure_disconnected()?;
        if let Some(last) = self.last_generation
            && self.spec.generation <= last
        {
            // The controller supplies a fresh generation. Direct callers may
            // resume the adapter without setting one after shutting it down.
            let next = last.checked_add(1).ok_or_else(|| {
                failure(
                    "recovery_failed",
                    "ACP connection generation exhausted",
                    false,
                )
            })?;
            self.set_generation(next);
        }
        self.open(Some(session_id)).map_err(|error| {
            if matches!(
                error.code.as_str(),
                "invalid_session_id" | "recovery_failed"
            ) {
                error
            } else {
                failure("recovery_failed", error.message, error.retryable)
            }
        })
    }

    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError> {
        match input.intent {
            SendIntent::SteerCurrent => {
                return Err(AdapterError::unsupported(
                    "This ACP agent does not declare current-turn steering",
                ));
            }
            SendIntent::QueueNext => {
                return Err(AdapterError::unsupported(
                    "ACP next-turn queueing is unavailable",
                ));
            }
            SendIntent::NewTurn => {}
        }
        if !input.attachments.is_empty() {
            return Err(AdapterError::unsupported("ACP prompt attachments"));
        }
        if self.cancel.is_some() {
            return Err(stop_unconfirmed("ACP has not confirmed the stop"));
        }
        if input.text.trim().is_empty() {
            return Err(failure(
                "invalid_input",
                "ACP requires a non-empty prompt",
                false,
            ));
        }
        let session = self
            .session
            .as_ref()
            .ok_or_else(|| failure("not_ready", "ACP session is not open", true))?;
        let guarded = self.facts.as_ref().is_some_and(|f| f.permission.is_some());
        if guarded && (session.revoked.load(Ordering::Acquire) || self.interactions.has_pending()) {
            return Err(AdapterError::unsupported("ACP mode changed"));
        }
        if matches!(
            self.config_status(),
            Some((_, _, ConfigOutcome::Pending | ConfigOutcome::Unknown))
        ) {
            return Err(failure(
                "config_unconfirmed",
                "ACP model selection needs verification",
                false,
            ));
        }
        if session.prompt_pending {
            return Err(failure(
                "turn_active",
                "An ACP prompt is already active",
                true,
            ));
        }
        if guarded {
            self.publish_guarded(input.text, None)?;
        } else {
            self.queue(BridgeCommand::Prompt(quote_goal(input.text), None))?;
        }
        if let Some(session) = &mut self.session {
            session.prompt_pending = true;
        }
        Ok(SendReceipt {
            accepted: true,
            destination: SendDestination::NewTurn,
        })
    }

    fn answer_approval(
        &mut self,
        meta: &EventMeta,
        id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), AdapterError> {
        self.validate_answer(meta)?;
        self.interactions.approval(id, decision)
    }

    fn answer_question(
        &mut self,
        meta: &EventMeta,
        id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        self.validate_answer(meta)?;
        self.interactions.form(id, Some(answers))
    }

    fn cancel_question(&mut self, meta: &EventMeta, id: &str) -> Result<(), AdapterError> {
        self.validate_answer(meta)?;
        self.interactions.form(id, None)
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        let active = self.has_active_operations();
        self.buffer_events(Duration::ZERO).map_err(|error| {
            if active {
                stop_unconfirmed(error)
            } else {
                error
            }
        })?;
        self.cancel_active()
    }

    fn discovery(&mut self, _: bool) -> Option<std::sync::Arc<crate::protocol::Discovery>> {
        let s = self.session.as_mut()?;
        s.skills.poll(&mut s.discovery);
        (s.is_opened() && self.terminal_error.is_none() && self.worker.as_ref()?.generation == self.spec.generation)
            .then(|| s.discovery.clone())
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        match (&self.worker, &self.session) {
            (Some(worker), Some(session)) if worker.generation == self.spec.generation => {
                session.commands.clone()
            }
            _ => Vec::new(),
        }
    }

    fn model_options(&self) -> Option<crate::protocol::ModelOptions> {
        let s = self.session.as_ref()?;
        let model = &s.settings.as_ref()?.model;
        if s.config.as_ref().is_some_and(|a| !a.ticket.retains_model_grant())
            || !s.is_opened()
            || self.terminal_error.is_some()
            || s.revoked.load(Ordering::Acquire)
            || s.meta.generation != self.spec.generation
            || s.has_active_operations()
            || self.cancel.is_some()
        {
            return None;
        }
        Some(crate::protocol::ModelOptions {
            source: s.source.clone(),
            option: model.id.clone(),
            current: model.current.clone(),
            values: model.values.clone(),
        })
    }
    fn reasoning_options(&self) -> Option<crate::protocol::ModelOptions> {
        let model = self.model_options()?;
        let choice = self.session.as_ref()?.settings.as_ref()?.effort.as_ref()?;
        Some(crate::protocol::ModelOptions {
            source: model.source, option: "effort".into(),
            current: choice.current.clone(), values: choice.values.clone(),
        })
    }

    fn model_result(&self, op: &CheckedOperation) -> Option<crate::protocol::OperationOutcome> {
        use crate::protocol::OperationOutcome::*;
        let session = self.session.as_ref()?;
        if matches!(op.action(), CheckedAction::AntigravityCompact { .. }) {
            return session.compaction.as_ref().map_or(Some(Unknown), |a| a.result(op));
        }
        if matches!(op.action(), CheckedAction::AntigravityUsage { .. }) {
            return session.usage_query.as_ref().map_or(Some(Unknown), |q| q.result(op.op_id()));
        }
        if matches!(op.action(), CheckedAction::Skill { .. }) {
            return session.skills.result(op.op_id());
        }
        if let Some(mode) = session.config.as_ref().and_then(|a| a.ticket.mode.as_ref()) {
            let verified = op
                .check_target(&session.meta, &mode.source, &mode.action)
                .is_ok()
                && matches!(self.config_status(), Some((id, Some(_), ConfigOutcome::Effective(actual)))
                    if id == op.op_id() && actual == mode.target)
                && mode.confirmed()
                && matches!(self.permission_fact(), Some(crate::protocol::PermissionFact::Antigravity(current))
                    if current.as_id() == mode.target);
            return Some(if verified { Applied } else { Unknown });
        }
        let CheckedAction::AntigravitySetConfig { value, option_id } = op.action() else {
            return Some(Rejected);
        };
        let Some((id, native, outcome)) = self.config_status() else {
            return Some(Unknown);
        };
        if id != op.op_id() {
            return Some(Unknown);
        }
        let change = session.config.as_ref()?.ticket.selection.as_ref()?;
        if *option_id != change.option || *value != change.target { return Some(Unknown); }
        let current = if option_id == "thought_level" {
            self.reasoning_options()
        } else {
            self.model_options()
        };
        match outcome {
            ConfigOutcome::Pending => None,
            ConfigOutcome::NotSent | ConfigOutcome::Rejected => Some(Rejected),
            ConfigOutcome::Effective(actual)
                if native.is_some() && current.is_some_and(|v| v.current == actual) =>
            {
                Some(if actual == *value { Applied } else { Mismatch })
            }
            _ => Some(Unknown),
        }
    }
    fn material_result(&self, op: &CheckedOperation) -> Option<crate::protocol::OperationOutcome> {
        AntigravityAdapter::material_result(self, op)
    }
    fn material_scope(&self) -> String {
        self.session.as_ref().filter(|s| !s.revoked.load(Ordering::Acquire))
            .map(|s| s.source.clone()).unwrap_or_default()
    }
    fn supports_materials(&self) -> bool {
        self.terminal_error.is_none()
            && self.worker.as_ref().is_some_and(|w| w.generation == self.spec.generation
                && (w.images || self.workspace_input().is_some()))
            && self.session.as_ref().is_some_and(|s| s.meta.generation == self.spec.generation)
    }
    fn workspace_input(&self) -> Option<crate::conversation::WorkspaceInput> {
        let s = self.session.as_ref()?;
        let facts = self.facts.as_ref()?;
        let worker = self.worker.as_ref()?;
        if !s.is_opened() || s.revoked.load(Ordering::Acquire)
            || worker.generation != self.spec.generation || s.meta.generation != self.spec.generation
            || !facts.confirmed || facts.id != s.id() || facts.permission.is_none()
            || self.terminal_error.is_some() || self.shutdown_signal.requested()
        {
            return None;
        }
        let selected = s.settings.as_ref().map(|m| &m.model.current);
        let model = selected.or(facts.model.as_ref())?;
        let receiver = worker.image_receiver.as_ref().filter(|host| {
            selected.is_some() && model.starts_with("gemini-")
                && model.len() + " · ".len() + host.len() <= 128
                && model.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        });
        let oauth_images = receiver.is_none()
            && worker.images
            && self.catalog_root.is_some()
            && !self
                .launch
                .environment()
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("GEMINI_API_KEY"))
            && !self
                .launch
                .arguments()
                .iter()
                .any(|v| matches!(v.as_str(), "--app-data-dir" | "--settings" | "--agent"))
            && {
                let env: std::collections::BTreeMap<_, _> = self
                    .launch
                    .environment()
                    .iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .collect();
                super::handoff::native_profile(&env).is_some()
            };
        let managed_images = receiver.is_none()
            && !oauth_images
            && worker.images
            && self.catalog_root.is_some()
            && self.managed_gateway_active()
            && !known_text_only_model(model);
        Some(crate::conversation::WorkspaceInput {
            session: s.id().to_owned(),
            label: receiver.map_or_else(|| model.clone(), |host| format!("{model} · {host}")),
            images: receiver.is_some() || oauth_images || managed_images,
        })
    }

    fn preflight_detach(&mut self) -> Option<crate::conversation::restore::RestoreFacts> {
        let worker = self.worker.as_ref()?;
        let session = self.session.as_ref()?;
        let menu = session.settings.as_ref()?;
        let facts = self.restore_facts()?;
        let managed = self.managed_gateway_active();
        // A session id alone doesn't establish the active API account. Reuse
        // the live authentication handshake, including its endpoint checks.
        if !self.handoff_authenticated() || worker.generation != session.meta.generation
            || !session.is_opened() || session.has_active_operations()
            || self.interactions.has_pending() || self.cancel.is_some()
            || session.usage_query.is_some() || session.compaction.is_some()
            || session.config.as_ref().is_some_and(|c| !c.ticket.retains_model_grant())
            || facts.id != session.id() || facts.model.as_ref() != Some(&menu.model.current)
            || facts.effort.as_deref() != menu.effort.as_ref().map(|e| e.current.as_str())
            || !super::handoff::supported_profile(&facts, managed)
        {
            return None;
        }
        Some(facts)
    }

    fn supports_interrupt(&self) -> bool { true }

    fn take_message_images(&mut self, event: &EventEnvelope) -> Option<crate::protocol::SentImages> {
        let session = self.session.as_mut()?;
        let ConversationEvent::MessageDone {
            role: crate::conversation::MessageRole::User, item_id, ..
        } = &event.event else { return None };
        if event.meta.provider != session.meta.provider || event.meta.card_id != session.meta.card_id
            || event.meta.session_id != session.meta.session_id || event.meta.generation != session.meta.generation
            || session.prompt_images.as_ref()?.message != *item_id
        {
            return None;
        }
        session.prompt_images.take()
    }

    fn execute_checked(&mut self, op: &CheckedOperation) -> Result<DispatchAck, AdapterError> {
        self.buffer_events(Duration::ZERO)?;
        if let CheckedAction::Turn { turn, guidance: None } = op.action() {
            let unsupported = || AdapterError::unsupported("ACP turn");
            let session = self.session.as_ref().ok_or_else(unsupported)?;
            op.check_connection(&session.meta)?;
            if op.source() != "turn" || self.interactions.has_pending()
                || self.cancel.is_some() || self.terminal_error.is_some()
                || !session.is_opened() || !session.can_cancel_prompt(turn)
                || session.meta.generation != self.spec.generation
            { return Err(unsupported()); }
            self.cancel_active()?;
            return Ok(op.ack(true, Some(turn.clone())));
        }
        if matches!(op.action(), CheckedAction::NativeMaterials) {
            return self.send_materials(op);
        }
        if let CheckedAction::Skill { name, version, text } = op.action() {
            return self.send_skill(op, name, version, text);
        }
        if let CheckedAction::AntigravityCompact { revision, task } = op.action() {
            return self.start_compaction(op, *revision, task.as_deref());
        }
        if let CheckedAction::SessionGoal {
            choice: crate::protocol::GoalChoice::StartNative,
            objective,
        } = op.action()
        {
            use crate::protocol::{CommandSource, Discovery, GoalView};
            let unavailable = || AdapterError::unsupported("ACP goal");
            let s = self.session.as_ref().ok_or_else(unavailable)?;
            op.check_connection(&s.meta)?;
            let revision: u64 = op
                .source()
                .parse()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(unavailable)?;
            let expected = CommandSource::NativeGoal(GoalView::native(revision.to_string(), false));
            if !s.is_opened()
                || s.has_active_operations()
                || s.prompt_pending
                || self.interactions.has_pending()
                || self.permission_fact().is_none()
                || !matches!(&*s.discovery, Discovery::Ready(items)
                    if items.iter().filter(|e|e.name=="goal").map(|e|&e.source).eq([&expected]))
            {
                return Err(unavailable());
            }
            // A bare /goal starts a long-running task as well. The card only
            // dispatches a non-empty, explicitly confirmed objective.
            self.publish_prompt(
                format!("/goal {}", quote_goal(objective.clone())),
                Some(revision),
            )?;
            let s = self.session.as_mut().ok_or_else(unavailable)?;
            s.prompt_pending = true;
            s.active_goal(Some(objective));
            return Ok(op.ack(true,None));
        }
        if let CheckedAction::AntigravityPlan { revision, .. } | CheckedAction::AntigravityUsage { revision } = op.action() {
            use crate::protocol::{CommandSource, Discovery};
            let unsupported = || AdapterError::unsupported("ACP command unavailable");
            let session = self.session.as_ref().ok_or_else(unsupported)?;
            op.check_connection(&session.meta)?;
            let (name, expected, text, query) = match op.action() {
                CheckedAction::AntigravityPlan { task, .. } =>
                    ("plan", CommandSource::AntigravityPlan { revision: *revision }, format!("/plan {task}"), None),
                CheckedAction::AntigravityUsage { .. } =>
                    ("usage", CommandSource::AntigravityUsage { revision: *revision }, "/usage".into(),
                        Some(usage::Query::new(op.op_id()))),
                _ => unreachable!(),
            };
            if op.source() != format!("acp/{name}") || !session.is_opened() || session.prompt_pending || self.permission_fact().is_none()
                || !matches!(&*session.discovery, Discovery::Ready(items) if items.iter().any(|i|
                    i.name == name && i.source == expected))
            { return Err(unsupported()); }
            self.publish_guarded(text, Some(*revision))?;
            let session = self.session.as_mut().ok_or_else(unsupported)?;
            session.prompt_pending = true;
            session.usage_query = query;
            return Ok(op.ack(true, None));
        }
        let unavailable = || AdapterError::unsupported("ACP configuration selection");
        let permission = self.permission_fact();
        let session = self.session.as_mut().ok_or_else(unavailable)?;
        if self.cancel.is_some()
            || !session.is_opened()
            || session.has_active_operations()
            || self.interactions.has_pending()
            || session.meta.generation != self.spec.generation
        {
            return Err(unavailable());
        }
        let (option_id, value, mode) = match op.action() {
            CheckedAction::Permission { .. }
            | CheckedAction::PermissionTarget { .. }
            | CheckedAction::RestoreAgAuto => {
                let from = permission.ok_or_else(unavailable)?;
                let (target, checked_action) = match op.action() {
                    CheckedAction::RestoreAgAuto => {
                        if from
                            != crate::protocol::PermissionFact::Antigravity(
                                crate::protocol::AgMode::Default,
                            )
                            || self.restore_settings.is_none()
                            || !session.auto_available
                        {
                            return Err(unavailable());
                        }
                        op.check_target(
                            &session.meta,
                            &session.source,
                            &CheckedAction::RestoreAgAuto,
                        )?;
                        ("auto", CheckedAction::RestoreAgAuto)
                    }
                    CheckedAction::PermissionTarget {
                        from: req_from,
                        target: req_target,
                    } => {
                        if *req_from != from || !session.mode_selectable {
                            return Err(unavailable());
                        }
                        let static_target = match req_target.as_str() {
                            "default" => "default",
                            "accept-edits" => "accept-edits",
                            "plan" => "plan",
                            "auto" => "auto",
                            _ => return Err(unavailable()),
                        };
                        let source_id = from
                            .permission_mode_id(ProviderId::Antigravity)
                            .ok_or_else(unavailable)?;
                        if !from.allows_permission_transition(
                            ProviderId::Antigravity,
                            source_id,
                            static_target,
                        ) || !session.available_modes.iter().any(|m| m == static_target)
                        {
                            return Err(unavailable());
                        }
                        let action = CheckedAction::PermissionTarget {
                            from,
                            target: static_target.to_owned(),
                        };
                        op.check_target(&session.meta, &session.source, &action)?;
                        (static_target, action)
                    }
                    CheckedAction::Permission { .. } => {
                        let action = CheckedAction::Permission { from };
                        op.check_target(&session.meta, &session.source, &action)?;
                        let target = from
                            .plan_change(ProviderId::Antigravity)
                            .ok_or_else(unavailable)?
                            .1;
                        (target, action)
                    }
                    _ => unreachable!(),
                };
                let mode = ModeChange {
                    source: session.source.clone(),
                    action: checked_action,
                    target,
                    original_model: session.settings.as_ref().map(|m| m.model.current.clone()),
                    restore_settings: self.restore_settings.clone(),
                    requests_seen: self.worker.as_ref().ok_or_else(unavailable)?.requests_seen,
                    settled: AtomicBool::new(false),
                    current: AtomicBool::new(false),
                    config: AtomicBool::new(false),
                };
                ("mode".to_owned(), target.to_owned(), Some(mode))
            }
            CheckedAction::AntigravitySetConfig { option_id, value } => {
                let menu = session.settings.as_ref().ok_or_else(unavailable)?;
                let choice = menu.option(option_id).ok_or_else(unavailable)?;
                if choice.current == *value || !choice.values.contains(value)
                    || (option_id == "thought_level" && permission.is_none())
                { return Err(unavailable()); }
                op.check_target(&session.meta, &session.source, &CheckedAction::AntigravitySetConfig {
                    option_id: choice.id.clone(), value: value.clone(),
                })?;
                (choice.id.clone(), value.clone(), None)
            }
            _ => return Err(unavailable()),
        };
        let selection = if mode.is_none() {
            let menu = session.settings.as_ref().ok_or_else(unavailable)?;
            Some(Selection {
                option: option_id.clone(), target: value.clone(), model: menu.model.current.clone(),
                mode: menu.mode.clone(), notice: OnceLock::new(), reply: OnceLock::new(),
            })
        } else { None };
        let ticket = Arc::new(ConfigTicket {
            mode, selection,
            writer_model_valid: OnceLock::new(),
            mode_selectable: session.mode_selectable,
            op_id: op.op_id().to_owned(),
            unclaimed: AtomicBool::new(true),
            native: OnceLock::new(),
            #[cfg(test)]
            claim_time: OnceLock::new(),
        });
        let command = BridgeCommand::Configure {
            ticket: ticket.clone(),
            expires: Instant::now() + MAX_POLL_WAIT,
            option_id,
            value,
        };
        session.settings = None;
        self.restore_settings = None;
        session.source = format!("acp:changing:{}", uuid::Uuid::new_v4());
        self.queue(command)?;
        self.session.as_mut().expect("connected session").config = Some(ConfigAttempt {
            ticket: ticket.clone(),
            outcome: ConfigOutcome::Pending,
        });
        if let Some(mode) = &ticket.mode {
            // Permission operations settle synchronously on the conversation
            // worker. Keep other envelopes buffered for normal processing.
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                self.buffer_events(self.shutdown_signal.wait_slice(MAX_POLL_WAIT)?)?;
                match self.config_status() {
                    Some((_, Some(_), ConfigOutcome::Effective(value))) if value == mode.target => {
                        if !mode.confirmed() {
                            continue;
                        }
                        if self.interactions.has_pending() || self.has_active_operations() {
                            break;
                        }
                        use crate::protocol::{AgMode, PermissionFact};
                        let Some(facts) = &mut self.facts else { break };
                        facts.permission = Some(PermissionFact::Antigravity(match mode.target {
                            "auto" => AgMode::Auto,
                            "accept-edits" => AgMode::AcceptEdits,
                            "plan" => AgMode::Plan,
                            "default" => AgMode::Default,
                            _ => break,
                        }));
                        mode.settled.store(true, Ordering::Release);
                        return Ok(op.ack(true, ticket.native.get().cloned()));
                    }
                    Some((_, _, ConfigOutcome::Pending)) => continue,
                    _ => break,
                }
            }
            if let Some(session) = &self.session {
                session.revoked.store(true, Ordering::Release);
            }
            return Ok(op.ack(false, None));
        }
        // Only local dispatch is known. Poll for the correlated outcome.
        Ok(op.ack(false, None))
    }

    fn set_model(&mut self, _model: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("ACP model selection"))
    }

    fn set_permission_mode(&mut self, _mode: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("ACP permission mode"))
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        self.facts = None;
        self.terminal_error = None;
        self.ready_pending = None;
        self.cancel = None;
        self.buffered.clear();
        self.diagnostics.clear();
        if let Some(mut worker) = self.worker.take() {
            worker.shutdown()?;
        }
        self.interactions = Interactions::default();
        if let Some(session) = self.session.take() {
            self.history = session.into_history();
        }
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError> {
        if !self.buffered.is_empty() {
            return Ok(std::mem::take(&mut self.buffered));
        }
        self.poll_wire(timeout)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CancelPhase {
    Requested,
    Sent,
    Failed,
}

fn known_text_only_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("deepseek-chat")
        || lower.contains("deepseek-reasoner")
        || lower.contains("deepseek-v3")
        || lower.contains("deepseek-r1")
        || lower.contains("deepseek-v4-pro")
        || lower.contains("o1-mini")
        || lower.contains("o3-mini")
        || lower.starts_with("qwq")
}

impl AntigravityAdapter {
    fn managed_gateway_active(&self) -> bool {
        if self
            .launch
            .arguments()
            .iter()
            .any(|v| matches!(v.as_str(), "--app-data-dir" | "--settings" | "--agent"))
        {
            return false;
        }
        let env: std::collections::BTreeMap<_, _> = self
            .launch
            .environment()
            .iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        super::handoff::managed_gateway_profile(&env).is_some()
    }

    fn handoff_authenticated(&self) -> bool {
        self.worker.as_ref().is_some_and(|worker| {
            worker.builtins.is_some_and(ServerBuild::supports_handoff)
                && (worker.image_receiver.is_some()
                    || self.managed_gateway_active()
                    || {
                        let env = self
                            .launch
                            .environment()
                            .iter()
                            .map(|(k, v)| (k.into(), v.into()))
                            .collect();
                        !self
                            .launch
                            .arguments()
                            .iter()
                            .any(|v| matches!(v.as_str(), "--app-data-dir" | "--settings" | "--agent"))
                            && super::handoff::native_profile(&env).is_some()
                    })
        })
    }
    fn cancel_active(&mut self) -> Result<(), AdapterError> {
        if self.cancel == Some(CancelPhase::Failed) {
            return Err(stop_unconfirmed(
                "ACP rejected the active prompt without confirming cancellation",
            ));
        }
        if !self.has_active_operations() {
            self.cancel = None;
            return Ok(());
        }
        if self.cancel.is_none() {
            self.cancel = Some(CancelPhase::Requested);
            if let Err(error) = self.queue(BridgeCommand::Cancel) {
                self.cancel = Some(CancelPhase::Failed);
                return Err(stop_unconfirmed(error));
            }
        }

        let deadline = Instant::now() + CANCEL_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(stop_unconfirmed(
                    "ACP did not return a terminal response after session/cancel",
                ));
            }
            self.buffer_events(remaining).map_err(stop_unconfirmed)?;
            if self.cancel == Some(CancelPhase::Failed) {
                return Err(stop_unconfirmed(
                    "ACP rejected the active prompt without confirming cancellation",
                ));
            }
            if !self.has_active_operations() {
                self.cancel = None;
                return Ok(());
            }
        }
    }

    fn has_active_operations(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(Session::has_active_operations)
    }

    fn buffer_events(&mut self, timeout: Duration) -> Result<(), AdapterError> {
        let events = self.poll_wire(timeout)?;
        self.buffered.extend(events);
        Ok(())
    }

    fn poll_wire(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError> {
        let Some(worker) = &self.worker else {
            return Ok(Vec::new());
        };
        if worker.generation != self.spec.generation {
            return Ok(Vec::new());
        }
        if let Some(error) = &self.terminal_error {
            return Err(error.clone());
        }

        let mut envelopes = Vec::new();
        if let Some(ready) = self.ready_pending.take() {
            envelopes.push(ready);
        }
        self.expire_interactions(false, &mut envelopes);
        let deadline = Instant::now() + timeout.min(MAX_POLL_WAIT);
        for index in 0..MAX_POLL_FRAMES {
            let wait = if index == 0 && envelopes.is_empty() {
                deadline.saturating_duration_since(Instant::now())
            } else {
                Duration::ZERO
            };
            let result = match self
                .worker
                .as_ref()
                .expect("connected worker")
                .receive(wait)
            {
                Ok(message) => self.route(message, &mut envelopes),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => Err(worker_gone("ACP worker exited")),
            };
            if let Err(error) = result {
                self.expire_interactions(true, &mut envelopes);
                self.terminal_error = Some(error.clone());
                if envelopes.is_empty() {
                    return Err(error);
                }
                break;
            }
            if !timeout.is_zero() && Instant::now() >= deadline {
                break;
            }
        }
        self.expire_interactions(false, &mut envelopes);
        if let Some(s) = &mut self.session {
            s.skills.check_receipt();
            if self.cancel.is_none() && self.terminal_error.is_none() && !self.interactions.has_pending()
                && let Some(event) = s.retry_notice(|id| {
                    crate::antigravity_catalog::Catalog::new(self.catalog_root.as_ref()?)
                        .resume_file(&self.spec.cwd, id)
                })
            {
                envelopes.push(event);
            }
        }
        Ok(envelopes)
    }

    fn expire_interactions(&mut self, all: bool, envelopes: &mut Vec<EventEnvelope>) {
        if let Some(session) = &mut self.session {
            let mut events = Vec::new();
            self.interactions.expire(all, &mut events);
            envelopes.extend(events.into_iter().map(|event| session.envelope(event)));
        }
    }
}

fn stop_unconfirmed(error: impl ToString) -> AdapterError {
    failure("stop_unconfirmed", error, true)
}

fn stale_generation() -> AdapterError {
    failure(
        "stale_generation",
        "ACP command belongs to a previous connection",
        false,
    )
}

fn worker_gone(error: impl ToString) -> AdapterError {
    failure("worker_gone", error, true)
}

pub(super) fn failure(code: &str, message: impl ToString, retryable: bool) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: message.to_string(),
        retryable,
    }
}

#[cfg(test)]
mod checked_tests;

#[cfg(test)]
mod process_tests;

mod process;
