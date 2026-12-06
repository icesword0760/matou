use std::{
    collections::VecDeque,
    future::{Future, poll_fn},
    path::PathBuf,
    pin::pin,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError},
    task::Poll,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client, Error as AcpError, UntypedMessage,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo, Responder,
        schema::{
            CLIENT_METHOD_NAMES, CancelNotification, ClientCapabilities, ContentBlock,
            ElicitationCapabilities, ElicitationFormCapabilities, Implementation,
            InitializeRequest, InitializeResponse, PromptRequest, PromptResponse,
            SessionNotification, StopReason, TextContent,
        },
    },
};
use tokio::sync::oneshot;

use crate::conversation::{
    Adapter, AdapterError, ApprovalDecision, CommandDescriptor, ConversationEvent, EventEnvelope,
    EventMeta, ProviderId, QuestionAnswer, SendDestination, SendInput, SendIntent, SendReceipt,
    StartSpec,
};

use super::{
    interactions::Interactions,
    protocol::{AcpDiagnostic, OpenedSession, open_session},
    session::{History, Session},
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_POLL_WAIT: Duration = Duration::from_millis(100);
const MAX_POLL_FRAMES: usize = 128;
const MAX_DIAGNOSTICS: usize = 64;

/// One synchronous adapter bound to one ACP process at a time.
pub struct AntigravityAdapter {
    launch: AcpAgentConfig,
    spec: StartSpec,
    startup_timeout: Duration,
    worker: Option<ConnectionThread>,
    last_generation: Option<u64>,
    session: Option<Session>,
    history: History,
    interactions: Interactions,
    diagnostics: VecDeque<AcpDiagnostic>,
    terminal_error: Option<AdapterError>,
    ready_pending: bool,
    cancel: Option<CancelPhase>,
    buffered: Vec<EventEnvelope>,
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
            startup_timeout: STARTUP_TIMEOUT,
            worker: None,
            last_generation: None,
            session: None,
            history: History::default(),
            interactions: Interactions::default(),
            diagnostics: VecDeque::new(),
            terminal_error: None,
            ready_pending: false,
            cancel: None,
            buffered: Vec::new(),
        }
    }

    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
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
        let timeout = self.startup_timeout;
        let (started, startup) = mpsc::sync_channel(1);
        let (events, received) = mpsc::channel();
        // A stop can immediately follow a prompt, before the bridge dequeues it.
        let (commands, incoming_commands) = async_channel::bounded(2);
        let (stop, shutdown) = oneshot::channel();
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
                            timeout,
                            started.clone(),
                            incoming_commands,
                            events.clone(),
                            shutdown,
                        ))
                    });
                if let Err(error) = result {
                    let _ = started.try_send(Err(error.clone()));
                    let _ = events.send(WireEvent::Failed(error));
                }
            })
            .map_err(|error| failure("worker_start", error, true))?;
        let worker = ConnectionThread {
            commands,
            events: received,
            stop: Some(stop),
            thread: Some(thread),
            generation: self.spec.generation,
        };
        let initialized = receive_startup(startup, timeout, "initialize_timeout")?;
        self.worker = Some(worker);
        Ok(initialized)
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
        let startup_code = if id.is_some() {
            "recovery_failed"
        } else {
            "session_timeout"
        };
        self.initialize()?;
        let (reply, received) = mpsc::sync_channel(1);
        let result = self
            .queue(BridgeCommand::Open {
                cwd: self.spec.cwd.clone(),
                id,
                reply,
            })
            .and_then(|()| receive_startup(received, self.startup_timeout, startup_code));
        match result {
            Ok(opened) => {
                let id = opened.id.clone();
                self.session = Some(Session::new(
                    &self.spec,
                    opened,
                    std::mem::take(&mut self.history),
                ));
                self.last_generation = Some(self.spec.generation);
                self.ready_pending = true;
                Ok(id)
            }
            Err(error) => {
                self.shutdown()?;
                Err(error)
            }
        }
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
            WireEvent::Unmapped(message) => self.retain_diagnostic(message),
            WireEvent::Request(message, responder) => {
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
            WireEvent::Notification(message) => {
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
                    if update["sessionUpdate"] == "available_commands_update" {
                        return session.update_commands(update);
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
                        WireEvent::PromptStarted(text) => session.begin_prompt(text, &mut events),
                        WireEvent::PromptFinished(reason) => {
                            if self.cancel.is_some() && reason.is_err() {
                                self.cancel = Some(CancelPhase::Failed);
                            }
                            self.interactions.expire(true, &mut events);
                            session.finish_prompt(reason, &mut events)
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

enum BridgeCommand {
    Open {
        cwd: PathBuf,
        id: Option<String>,
        reply: SyncSender<Result<OpenedSession, AdapterError>>,
    },
    Prompt(String),
    Cancel,
}

enum WireEvent {
    Notification(UntypedMessage),
    Unmapped(UntypedMessage),
    Request(UntypedMessage, Responder),
    Opened,
    PromptStarted(String),
    PromptFinished(Result<StopReason, AdapterError>),
    CancelSent,
    Failed(AdapterError),
}

struct ConnectionThread {
    commands: async_channel::Sender<BridgeCommand>,
    events: Receiver<WireEvent>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    generation: u64,
}

impl ConnectionThread {
    fn shutdown(&mut self) -> Result<(), AdapterError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| worker_gone("ACP worker panicked"))?;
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
    reply: Receiver<Result<T, AdapterError>>,
    timeout: Duration,
    timeout_code: &str,
) -> Result<T, AdapterError> {
    reply
        .recv_timeout(timeout.saturating_add(MAX_POLL_WAIT))
        .map_err(|error| match error {
            RecvTimeoutError::Timeout => {
                failure(timeout_code, "ACP startup response timed out", true)
            }
            RecvTimeoutError::Disconnected => worker_gone("ACP worker exited during startup"),
        })?
}

async fn run_connection(
    launch: AcpAgent,
    timeout: Duration,
    started: SyncSender<Result<InitializeResponse, AdapterError>>,
    commands: async_channel::Receiver<BridgeCommand>,
    events: Sender<WireEvent>,
    shutdown: oneshot::Receiver<()>,
) -> Result<(), AdapterError> {
    let notifications = events.clone();
    let requests = events.clone();
    Client
        .v1()
        .name("matou")
        .on_receive_notification(
            async move |message: UntypedMessage, _| {
                let _ = notifications.send(WireEvent::Notification(message));
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |message: UntypedMessage, responder, _| {
                if message.method() == CLIENT_METHOD_NAMES.session_request_permission
                    || message.method() == CLIENT_METHOD_NAMES.elicitation_create
                {
                    let _ = requests.send(WireEvent::Request(message, responder));
                    return Ok(());
                }
                let _ = requests.send(WireEvent::Unmapped(message));
                responder.respond_with_error(AcpError::method_not_found())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(launch, async move |connection| {
            let initialized = match initialize_agent(&connection, timeout).await {
                Ok(initialized) => initialized,
                Err(error) => {
                    let _ = started.send(Err(error));
                    return Ok(Ok(()));
                }
            };
            let capabilities = initialized.agent_capabilities.clone();
            if started.send(Ok(initialized)).is_err() {
                return Ok(Ok(()));
            }

            let mut shutdown = pin!(shutdown);
            let mut closed = pin!(connection.incoming_closed());
            let mut command_loop = pin!(async {
                let mut session_id = None;
                while let Ok(command) = commands.recv().await {
                    match command {
                        BridgeCommand::Open { cwd, id, reply } => {
                            let output = events.clone();
                            let result = open_session(
                                &connection,
                                &capabilities,
                                cwd,
                                id,
                                timeout,
                                move || {
                                    let _ = output.send(WireEvent::Opened);
                                },
                            )
                            .await;
                            if let Ok(opened) = &result {
                                session_id = Some(opened.id.clone());
                            }
                            let _ = reply.send(result);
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
                        BridgeCommand::Prompt(text) => {
                            let id = session_id
                                .as_ref()
                                .ok_or_else(|| worker_gone("ACP session is not open"))?;
                            queue_prompt(&connection, id, text, &events)?;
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
        })
        .await
        .map_err(worker_gone)?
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
    );
    let output = events.clone();
    connection
        .prepare_request(request)
        .on_receiving_result(async move |result: Result<PromptResponse, AcpError>| {
            let reason = result
                .map(|response| response.stop_reason)
                .map_err(|error| failure("prompt_failed", error, false));
            let _ = output.send(WireEvent::PromptFinished(reason));
            Ok(())
        })
        .map_err(worker_gone)?;
    events
        .send(WireEvent::PromptStarted(text))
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
    fn set_generation(&mut self, generation: u64) {
        if self.spec.generation != generation {
            self.buffered.clear();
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
        if session.prompt_pending {
            return Err(failure(
                "turn_active",
                "An ACP prompt is already active",
                true,
            ));
        }
        self.queue(BridgeCommand::Prompt(input.text))?;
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

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        match (&self.worker, &self.session) {
            (Some(worker), Some(session)) if worker.generation == self.spec.generation => {
                session.commands.clone()
            }
            _ => Vec::new(),
        }
    }

    fn set_model(&mut self, _model: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("ACP model selection"))
    }

    fn set_permission_mode(&mut self, _mode: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("ACP permission mode"))
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        self.terminal_error = None;
        self.ready_pending = false;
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

impl AntigravityAdapter {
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
        if std::mem::take(&mut self.ready_pending)
            && let Some(session) = &mut self.session
        {
            envelopes.push(session.envelope(ConversationEvent::Ready));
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
