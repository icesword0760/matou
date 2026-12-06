use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use uuid::Uuid;

use super::{INITIALIZE, SESSION_PROMPT, SESSION_RESUME, SHUTDOWN};
use super::{launch::{DshLaunch, DshProcess, failure}, protocol::{DshInbound, DshOutbound, RequestId}};
use crate::conversation::{
    Adapter, AdapterError, ApprovalDecision, CommandDescriptor, ConversationEvent,
    EventEnvelope, EventMeta, ProviderId, QuestionAnswer, SendDestination, SendInput, SendIntent,
    SendReceipt, StartSpec,
};

const MAX_POLL_WAIT: Duration = Duration::from_millis(100);
const MAX_POLL_FRAMES: usize = 64;

pub struct DshAdapter {
    launch: DshLaunch,
    spec: StartSpec,
    startup_timeout: Duration,
    control_timeout: Duration,
    process: Option<DshProcess>,
    next_rpc: i64,
    session_id: Option<String>,
    generation: Option<u64>,
    sequence: u64,
    initialization: Option<Value>,
    events: Vec<EventEnvelope>,
    buffered: VecDeque<DshInbound>,
    diagnostics: VecDeque<DshInbound>,
    terminal_error: Option<AdapterError>,
}

impl DshAdapter {
    pub fn new(launch: DshLaunch, spec: StartSpec) -> Self {
        Self {
            launch,
            spec,
            startup_timeout: Duration::from_secs(10),
            control_timeout: Duration::from_secs(2),
            process: None,
            next_rpc: 0,
            session_id: None,
            generation: None,
            sequence: 0,
            initialization: None,
            events: Vec::new(),
            buffered: VecDeque::new(),
            diagnostics: VecDeque::new(),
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

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub fn take_diagnostics(&mut self) -> Vec<DshInbound> {
        self.diagnostics.drain(..).collect()
    }

    fn connect(&mut self, expected: Option<&str>) -> Result<String, AdapterError> {
        if self.process.is_some() {
            return Err(failure("already_running", "DSH SDK is already running", false));
        }
        if self.spec.provider != ProviderId::Dsh {
            return Err(failure("wrong_identity", "DSH adapter received another provider", false));
        }
        if expected.is_some_and(|id| id.trim().is_empty()) {
            return Err(failure("invalid_session", "DSH session ID is empty", false));
        }
        self.next_rpc = 0;
        self.sequence = 0;
        self.events.clear();
        self.buffered.clear();
        self.diagnostics.clear();
        self.terminal_error = None;
        self.initialization = None;
        self.session_id = None;
        self.process = Some(DshProcess::spawn(&self.launch, &self.spec.cwd)?);

        let result = self.handshake(expected);
        match result {
            Ok(id) => {
                self.session_id = Some(id.clone());
                self.emit(ConversationEvent::Ready);
                Ok(id)
            }
            Err(error) => {
                let _ = self.close_process();
                Err(error)
            }
        }
    }

    fn handshake(&mut self, expected: Option<&str>) -> Result<String, AdapterError> {
        let cwd = self
            .spec
            .cwd
            .to_str()
            .filter(|cwd| !cwd.trim().is_empty())
            .ok_or_else(|| failure("invalid_cwd", "DSH requires a Unicode working directory", false))?;
        let initialization = self.rpc(
            INITIALIZE,
            json!({
                "cwd": cwd,
                "approvalRequests": true,
                "provider": self.launch.provider,
                "model": self.launch.model,
                "capabilities": {"userQuestions": true},
            }),
            self.startup_timeout,
            "initialize_timeout",
        )?;
        let server_info = &initialization["serverInfo"];
        if server_info["name"].as_str().is_none_or(str::is_empty)
            || server_info["version"].as_str().is_none_or(str::is_empty)
        {
            return Err(failure(
                "invalid_initialization",
                "DSH initialize omitted serverInfo.name or serverInfo.version",
                false,
            ));
        }
        self.initialization = Some(initialization);
        let id = expected
            .map(str::to_owned)
            .unwrap_or_else(|| format!("matou-{}", Uuid::new_v4().simple()));
        if let Some(expected) = expected {
            self.rpc(
                SESSION_RESUME,
                json!({"sessionId": expected}),
                self.startup_timeout,
                "resume_timeout",
            )?;
        }
        Ok(id)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<RequestId, AdapterError> {
        self.next_rpc = self
            .next_rpc
            .checked_add(1)
            .ok_or_else(|| failure("request_id_exhausted", "DSH RPC request ids exhausted", false))?;
        let id = RequestId::Number(self.next_rpc);
        self.write(&DshOutbound::Request {
            id: id.clone(),
            method: method.into(),
            params,
        })?;
        Ok(id)
    }

    fn rpc(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        timeout_code: &str,
    ) -> Result<Value, AdapterError> {
        let id = self.request(method, params)?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(failure(timeout_code, format!("DSH {method} timed out"), true));
            }
            let frame = match self.buffered.pop_front() {
                Some(frame) => Some(frame),
                None => self.read(remaining)?,
            };
            let Some(frame) = frame else {
                return Err(failure(timeout_code, format!("DSH {method} timed out"), true));
            };
            match frame {
                DshInbound::Response { id: response_id, result, error } if response_id == id => {
                    if let Some(error) = error {
                        let message = error["message"].as_str().unwrap_or("DSH RPC rejected");
                        return Err(failure("rpc_rejected", format!("{method}: {message}"), false));
                    }
                    return Ok(result.unwrap_or(Value::Null));
                }
                DshInbound::Response { .. } => self.diagnostics.push_back(frame),
                other => self.route_frame(other)?,
            }
        }
    }

    fn route_frame(&mut self, frame: DshInbound) -> Result<(), AdapterError> {
        match &frame {
            DshInbound::Notification { method, .. }
                if matches!(method.as_str(), super::SESSION_EVENT | super::SESSION_STATUS) =>
            {
                self.diagnostics.push_back(frame);
            }
            _ => self.diagnostics.push_back(frame),
        }
        Ok(())
    }

    fn read(&mut self, timeout: Duration) -> Result<Option<DshInbound>, AdapterError> {
        self.process
            .as_mut()
            .ok_or_else(|| failure("not_running", "DSH SDK is stopped", false))?
            .read(timeout.min(MAX_POLL_WAIT))
    }

    fn write(&self, frame: &DshOutbound) -> Result<(), AdapterError> {
        self.process
            .as_ref()
            .ok_or_else(|| failure("not_running", "DSH SDK is stopped", false))?
            .write(frame)
    }

    fn emit(&mut self, event: ConversationEvent) {
        let Some(session_id) = self.session_id.clone() else {
            return;
        };
        self.sequence += 1;
        self.events.push(EventEnvelope {
            meta: EventMeta {
                provider: ProviderId::Dsh,
                card_id: self.spec.card_id.clone(),
                session_id,
                generation: self.generation.unwrap_or(self.spec.generation),
                sequence: self.sequence,
            },
            event,
        });
    }

    fn close_process(&mut self) -> Result<(), AdapterError> {
        if let Some(process) = self.process.as_mut() {
            process.shutdown()?;
        }
        self.process = None;
        Ok(())
    }
}

impl Adapter for DshAdapter {
    fn set_generation(&mut self, generation: u64) {
        self.spec.generation = generation;
    }

    fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError> {
        if self.process.is_some() {
            return Err(failure("already_running", "DSH SDK is already running", false));
        }
        self.spec = spec;
        self.generation = Some(self.spec.generation);
        self.connect(None)
    }

    fn resume(&mut self, session_id: String) -> Result<String, AdapterError> {
        let generation = self
            .generation
            .unwrap_or(self.spec.generation)
            .checked_add(1)
            .ok_or_else(|| failure("generation_exhausted", "DSH generation exhausted", false))?;
        self.generation = Some(generation.max(self.spec.generation));
        self.close_process()?;
        self.connect(Some(&session_id))
    }

    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError> {
        if input.intent != SendIntent::NewTurn {
            return Err(AdapterError::unsupported("DSH SDK has no steer or queue method"));
        }
        if input.text.trim().is_empty() {
            return Err(failure("invalid_input", "DSH requires non-empty input", false));
        }
        if !input.attachments.is_empty() {
            return Err(AdapterError::unsupported("DSH attachments"));
        }
        let session_id = self
            .session_id
            .clone()
            .ok_or_else(|| failure("not_ready", "DSH session is not ready", false))?;
        let result = self.rpc(
            SESSION_PROMPT,
            json!({
                "sessionId": session_id,
                "contentBlocks": [{"type":"text", "text": input.text}],
            }),
            self.control_timeout,
            "prompt_timeout",
        )?;
        if result["messageId"].as_str().is_none_or(str::is_empty) {
            return Err(failure("invalid_response", "DSH prompt omitted messageId", false));
        }
        Ok(SendReceipt {
            accepted: true,
            destination: SendDestination::NewTurn,
        })
    }

    fn answer_approval(
        &mut self,
        _meta: &EventMeta,
        _request_id: &str,
        _decision: ApprovalDecision,
    ) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("DSH approvals are added in Task 4"))
    }

    fn answer_question(
        &mut self,
        _meta: &EventMeta,
        _request_id: &str,
        _answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("DSH questions are added in Task 4"))
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("DSH has no interrupt method; close the SDK process"))
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        Vec::new()
    }

    fn set_model(&mut self, _model: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("DSH model is fixed during initialize"))
    }

    fn set_permission_mode(&mut self, _mode: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("DSH permissions are controlled by approval requests"))
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        if self.process.is_some() && self.session_id.is_some() {
            let _ = self.rpc(SHUTDOWN, Value::Null, self.control_timeout, "shutdown_timeout");
        }
        self.close_process()?;
        self.session_id = None;
        self.initialization = None;
        self.terminal_error = None;
        self.buffered.clear();
        self.diagnostics.clear();
        self.events.clear();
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
            let remaining = if self.events.is_empty() {
                deadline.saturating_duration_since(Instant::now())
            } else {
                Duration::ZERO
            };
            let frame = match self.read(remaining) {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(error) if self.events.is_empty() => return Err(error),
                Err(error) => {
                    self.terminal_error = Some(error);
                    break;
                }
            };
            self.route_frame(frame)?;
        }
        Ok(std::mem::take(&mut self.events))
    }
}
