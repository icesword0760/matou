use std::{
    future::{Future, poll_fn},
    pin::pin,
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    task::Poll,
    thread::{self, JoinHandle},
    time::Duration,
};

use agent_client_protocol::{
    AcpAgent, Agent, Client,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo,
        schema::{Implementation, InitializeRequest, InitializeResponse},
    },
};
use tokio::sync::oneshot;

use crate::conversation::{
    Adapter, AdapterError, ApprovalDecision, CommandDescriptor, EventEnvelope, EventMeta,
    QuestionAnswer, SendInput, SendReceipt, StartSpec,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_POLL_WAIT: Duration = Duration::from_millis(100);

/// One synchronous adapter bound to one ACP process at a time.
pub struct AntigravityAdapter {
    launch: AcpAgent,
    startup_timeout: Duration,
    worker: Option<ConnectionThread>,
    terminal_error: Option<AdapterError>,
}

impl AntigravityAdapter {
    pub fn agy(spec: StartSpec) -> Result<Self, AdapterError> {
        let launch = AcpAgent::from_args(["agy", "acp"])
            .map_err(|error| failure("invalid_launch", error, false))?;
        Ok(Self::new(launch, spec))
    }

    pub fn new(launch: AcpAgent, _spec: StartSpec) -> Self {
        Self {
            launch,
            startup_timeout: STARTUP_TIMEOUT,
            worker: None,
            terminal_error: None,
        }
    }

    pub fn with_startup_timeout(mut self, timeout: Duration) -> Self {
        self.startup_timeout = timeout;
        self
    }

    #[cfg(feature = "conversation-fake")]
    pub fn initialize_for_test(&mut self) -> Result<InitializeResponse, AdapterError> {
        self.initialize()
    }

    fn initialize(&mut self) -> Result<InitializeResponse, AdapterError> {
        if self.worker.is_some() {
            return Err(failure(
                "already_running",
                "ACP is already connected",
                false,
            ));
        }

        let launch = AcpAgent::new(self.launch.config().clone());
        let timeout = self.startup_timeout;
        let (started, startup) = mpsc::sync_channel(1);
        let (events, received) = mpsc::channel();
        let (stop, shutdown) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("matou-antigravity-acp".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .map_err(|error| failure("worker_start", error, true))
                    .and_then(|runtime| {
                        runtime.block_on(run_connection(launch, timeout, started.clone(), shutdown))
                    });
                if let Err(error) = result {
                    let _ = started.try_send(Err(error.clone()));
                    let _ = events.send(error);
                }
            })
            .map_err(|error| failure("worker_start", error, true))?;
        let worker = ConnectionThread {
            events: received,
            stop: Some(stop),
            thread: Some(thread),
        };
        let initialized = startup
            .recv_timeout(timeout.saturating_add(MAX_POLL_WAIT))
            .map_err(|error| match error {
                RecvTimeoutError::Timeout => {
                    failure("initialize_timeout", "ACP initialization timed out", true)
                }
                RecvTimeoutError::Disconnected => {
                    worker_gone("ACP worker exited during initialization")
                }
            })??;
        self.worker = Some(worker);
        Ok(initialized)
    }
}

struct ConnectionThread {
    events: Receiver<AdapterError>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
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
}

impl Drop for ConnectionThread {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

async fn run_connection(
    launch: AcpAgent,
    timeout: Duration,
    started: SyncSender<Result<InitializeResponse, AdapterError>>,
    shutdown: oneshot::Receiver<()>,
) -> Result<(), AdapterError> {
    Client
        .v1()
        .name("matou")
        .connect_with(launch, async move |connection| {
            let initialized = initialize_agent(&connection, timeout).await;
            let failed = initialized.is_err();
            if started.send(initialized).is_err() || failed {
                return Ok(Ok(()));
            }

            let mut shutdown = pin!(shutdown);
            let mut closed = pin!(connection.incoming_closed());
            Ok(poll_fn(|cx| {
                if shutdown.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Ok(()));
                }
                if closed.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Err(worker_gone("ACP agent closed its output")));
                }
                Poll::Pending
            })
            .await)
        })
        .await
        .map_err(worker_gone)?
}

async fn initialize_agent(
    connection: &ConnectionTo<Agent>,
    timeout: Duration,
) -> Result<InitializeResponse, AdapterError> {
    let request = InitializeRequest::new(ProtocolVersion::V1)
        .client_info(Implementation::new("matou", env!("CARGO_PKG_VERSION")));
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
    fn set_generation(&mut self, _generation: u64) {}

    fn start(&mut self, _spec: StartSpec) -> Result<String, AdapterError> {
        Err(AdapterError::unsupported("ACP session/new"))
    }

    fn resume(&mut self, _session_id: String) -> Result<String, AdapterError> {
        Err(AdapterError::unsupported("ACP session/resume"))
    }

    fn send(&mut self, _input: SendInput) -> Result<SendReceipt, AdapterError> {
        Err(AdapterError::unsupported("ACP session/prompt"))
    }

    fn answer_approval(
        &mut self,
        _meta: &EventMeta,
        _id: &str,
        _decision: ApprovalDecision,
    ) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("ACP permission answer"))
    }

    fn answer_question(
        &mut self,
        _meta: &EventMeta,
        _id: &str,
        _answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("ACP question answer"))
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("ACP session/cancel"))
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        Vec::new()
    }

    fn set_model(&mut self, _model: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("ACP model selection"))
    }

    fn set_permission_mode(&mut self, _mode: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("ACP permission mode"))
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        self.terminal_error = None;
        if let Some(mut worker) = self.worker.take() {
            worker.shutdown()?;
        }
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError> {
        if let Some(error) = &self.terminal_error {
            return Err(error.clone());
        }
        let Some(worker) = &self.worker else {
            return Ok(Vec::new());
        };
        let next = if timeout.is_zero() {
            worker.events.try_recv().map_err(|error| match error {
                TryRecvError::Empty => RecvTimeoutError::Timeout,
                TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
            })
        } else {
            worker.events.recv_timeout(timeout.min(MAX_POLL_WAIT))
        };
        let error = match next {
            Ok(error) => error,
            Err(RecvTimeoutError::Timeout) => return Ok(Vec::new()),
            Err(RecvTimeoutError::Disconnected) => worker_gone("ACP worker exited"),
        };
        self.terminal_error = Some(error.clone());
        Err(error)
    }
}

fn worker_gone(error: impl ToString) -> AdapterError {
    failure("worker_gone", error, true)
}

fn failure(code: &str, message: impl ToString, retryable: bool) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: message.to_string(),
        retryable,
    }
}
