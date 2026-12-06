use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::super::{
    Adapter, AdapterError, ApprovalDecision, CommandDescriptor, ConversationEvent, EventEnvelope,
    EventMeta, ProviderId, QuestionAnswer, SendInput, SendReceipt, StartSpec,
};
use super::{
    CodexLaunch,
    process::{AppServer, failure},
    protocol::{CodexInbound, CodexOutbound, RequestId},
    stream::Stream,
};

const MAX_POLL_WAIT: Duration = Duration::from_millis(100);
const MAX_POLL_FRAMES: usize = 64;
const MAX_UNMAPPED_FRAMES: usize = 64;

pub struct CodexAdapter {
    launch: CodexLaunch,
    spec: StartSpec,
    startup_timeout: Duration,
    control_timeout: Duration,
    process: Option<AppServer>,
    next_rpc: i64,
    session_id: Option<String>,
    sequence: u64,
    initialization: Option<Value>,
    model: Option<String>,
    approval_policy: Option<String>,
    buffered: VecDeque<CodexInbound>,
    events: Vec<EventEnvelope>,
    stream: Stream,
    unmapped: VecDeque<CodexInbound>,
    terminal_error: Option<AdapterError>,
}

impl CodexAdapter {
    pub fn new(launch: CodexLaunch, spec: StartSpec) -> Self {
        Self {
            launch,
            spec,
            startup_timeout: Duration::from_secs(10),
            control_timeout: Duration::from_secs(2),
            process: None,
            next_rpc: 0,
            session_id: None,
            sequence: 0,
            initialization: None,
            model: None,
            approval_policy: None,
            buffered: VecDeque::new(),
            events: Vec::new(),
            stream: Stream::default(),
            unmapped: VecDeque::new(),
            terminal_error: None,
        }
    }

    pub fn with_timeouts(mut self, startup: Duration, control: Duration) -> Self {
        self.startup_timeout = startup;
        self.control_timeout = control;
        self
    }

    pub fn initialization(&self) -> Option<&Value> {
        self.initialization.as_ref()
    }

    fn connect(&mut self, expected: Option<&str>) -> Result<String, AdapterError> {
        if self.process.is_some() {
            return Err(failure(
                "already_running",
                "Codex app-server is already running",
                false,
            ));
        }
        if self.spec.provider != ProviderId::Codex
            || expected.is_some_and(|id| id.trim().is_empty())
        {
            return Err(failure(
                "invalid_session",
                "Codex requires a valid thread identity",
                false,
            ));
        }
        self.next_rpc = 0;
        self.sequence = 0;
        self.process = Some(AppServer::spawn(&self.launch, &self.spec.cwd)?);
        match self.handshake(expected) {
            Ok(thread_id) => {
                self.session_id = Some(thread_id.clone());
                self.emit(ConversationEvent::Ready);
                Ok(thread_id)
            }
            Err(error) => {
                self.shutdown()?;
                Err(error)
            }
        }
    }

    fn handshake(&mut self, expected: Option<&str>) -> Result<String, AdapterError> {
        let initialization = self.rpc(
            "initialize",
            json!({
                "clientInfo": {"name":"matou", "version":env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi":true},
            }),
            self.startup_timeout,
            "initialize_timeout",
        )?;
        for field in ["codexHome", "platformFamily", "platformOs", "userAgent"] {
            if initialization[field].as_str().is_none_or(str::is_empty) {
                return Err(failure(
                    "invalid_initialization",
                    format!("Missing {field}"),
                    false,
                ));
            }
        }
        self.write(&CodexOutbound::Notification {
            method: "initialized".into(),
        })?;
        let mut params = json!({"cwd": self.spec.cwd});
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        if let Some(policy) = &self.approval_policy {
            params["approvalPolicy"] = json!(policy);
        }
        let method = if let Some(id) = expected {
            params["threadId"] = json!(id);
            "thread/resume"
        } else {
            "thread/start"
        };
        let reply = self.rpc(method, params, self.startup_timeout, "thread_timeout")?;
        let id = reply["thread"]["id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| failure("invalid_thread", "Codex returned no thread id", false))?;
        if expected.is_some_and(|expected| id != expected) {
            return Err(failure(
                "wrong_thread",
                "Codex resumed a different thread",
                false,
            ));
        }
        self.initialization = Some(initialization);
        Ok(id.to_owned())
    }

    fn rpc(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        timeout_code: &str,
    ) -> Result<Value, AdapterError> {
        self.next_rpc += 1;
        let id = RequestId::Number(self.next_rpc);
        self.write(&CodexOutbound::Request {
            id: id.clone(),
            method: method.into(),
            params,
        })?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(failure(timeout_code, method, true));
            }
            match self.read(remaining)? {
                Some(CodexInbound::Response {
                    id: response_id,
                    result,
                    error,
                }) if response_id == id => {
                    return match error {
                        Some(error) => {
                            Err(failure("rpc_rejected", format!("{method}: {error}"), false))
                        }
                        None => Ok(result.unwrap_or(Value::Null)),
                    };
                }
                Some(frame) if self.session_id.is_some() => self.route(frame)?,
                Some(frame) => {
                    if self.buffered.len() >= MAX_POLL_FRAMES {
                        return Err(failure("rpc_backlog", method, true));
                    }
                    self.buffered.push_back(frame);
                }
                None => return Err(failure(timeout_code, method, true)),
            }
        }
    }

    /// Recent provider frames without a shared conversation projection.
    pub fn take_unmapped_frames(&mut self) -> Vec<CodexInbound> {
        self.unmapped.drain(..).collect()
    }

    fn route(&mut self, frame: CodexInbound) -> Result<(), AdapterError> {
        if let CodexInbound::Notification { method, params } = &frame
            && let Some(thread) = &self.session_id
            && let Some(events) = self.stream.notification(thread, method, params)?
        {
            for event in events {
                self.emit(event);
            }
        } else {
            if self.unmapped.len() == MAX_UNMAPPED_FRAMES {
                self.unmapped.pop_front();
            }
            self.unmapped.push_back(frame);
        }
        Ok(())
    }

    fn read(&mut self, timeout: Duration) -> Result<Option<CodexInbound>, AdapterError> {
        self.process
            .as_mut()
            .ok_or_else(|| failure("not_running", "Codex app-server is stopped", false))?
            .read(timeout)
    }

    fn write(&self, frame: &CodexOutbound) -> Result<(), AdapterError> {
        self.process
            .as_ref()
            .ok_or_else(|| failure("not_running", "Codex app-server is stopped", false))?
            .write(frame)
    }

    fn emit(&mut self, event: ConversationEvent) {
        let Some(session_id) = &self.session_id else {
            return;
        };
        self.sequence += 1;
        self.events.push(EventEnvelope {
            meta: EventMeta {
                provider: ProviderId::Codex,
                card_id: self.spec.card_id.clone(),
                session_id: session_id.clone(),
                generation: self.spec.generation,
                sequence: self.sequence,
            },
            event,
        });
    }
}

impl Adapter for CodexAdapter {
    fn set_generation(&mut self, generation: u64) {
        self.spec.generation = generation;
    }

    fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError> {
        if self.process.is_some() {
            return Err(failure(
                "already_running",
                "Codex app-server is already running",
                false,
            ));
        }
        self.spec = spec;
        self.connect(None)
    }

    fn resume(&mut self, session_id: String) -> Result<String, AdapterError> {
        self.connect(Some(&session_id))
    }

    fn send(&mut self, _input: SendInput) -> Result<SendReceipt, AdapterError> {
        Err(AdapterError::unsupported("Codex turn input"))
    }

    fn answer_approval(
        &mut self,
        _meta: &EventMeta,
        _request_id: &str,
        _decision: ApprovalDecision,
    ) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("Codex approval"))
    }

    fn answer_question(
        &mut self,
        _meta: &EventMeta,
        _request_id: &str,
        _answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("Codex question"))
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        Ok(())
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        Vec::new()
    }

    fn set_model(&mut self, model: &str) -> Result<(), AdapterError> {
        if model.trim().is_empty() {
            return Err(failure("invalid_model", "Expected a model id", false));
        }
        self.model = Some(model.into());
        Ok(())
    }

    fn set_permission_mode(&mut self, mode: &str) -> Result<(), AdapterError> {
        self.approval_policy = match mode {
            "default" => None,
            "untrusted" | "on-request" | "never" => Some(mode.into()),
            _ => return Err(AdapterError::unsupported("Codex approval policy")),
        };
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        if let Some(process) = self.process.as_mut() {
            process.shutdown()?;
        }
        self.process = None;
        self.session_id = None;
        self.initialization = None;
        self.buffered.clear();
        self.events.clear();
        self.stream = Stream::default();
        self.unmapped.clear();
        self.terminal_error = None;
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError> {
        if !self.events.is_empty() || self.process.is_none() {
            return Ok(std::mem::take(&mut self.events));
        }
        if let Some(error) = &self.terminal_error {
            return Err(error.clone());
        }
        let deadline = Instant::now() + timeout.min(MAX_POLL_WAIT);
        for _ in 0..MAX_POLL_FRAMES {
            let next = match self.buffered.pop_front() {
                Some(frame) => Ok(Some(frame)),
                None => self.read(if self.events.is_empty() {
                    deadline.saturating_duration_since(Instant::now())
                } else {
                    Duration::ZERO
                }),
            };
            let result = match next {
                Ok(Some(frame)) => self.route(frame),
                Ok(None) => break,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                self.terminal_error = Some(error.clone());
                if self.events.is_empty() {
                    return Err(error);
                }
                break;
            }
        }
        Ok(std::mem::take(&mut self.events))
    }
}
