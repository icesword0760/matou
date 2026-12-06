use std::time::{Duration, Instant};

use serde_json::{Value, json};
use uuid::Uuid;

use super::super::{
    Adapter, AdapterError, ApprovalDecision, CommandDescriptor, ConversationEvent, EventEnvelope,
    EventMeta, MessageRole, ProviderId, QuestionAnswer, RequestOutcome, SendDestination, SendInput,
    SendIntent, SendReceipt, StartSpec, TurnEndReason,
};
use super::{
    ClaudeLaunch,
    permissions::{Permissions, ToolRequest, resolved},
    process::{ClaudeProcess, adapter_error},
    protocol::{ClaudeInbound, ClaudeOutbound, decode_line},
    turn::{ClaudeStream, tool_results},
};

const MAX_POLL_WAIT: Duration = Duration::from_millis(100);
const MAX_POLL_FRAMES: usize = 128;

pub struct ClaudeAdapter {
    launch: ClaudeLaunch,
    spec: StartSpec,
    startup_timeout: Duration,
    control_timeout: Duration,
    process: Option<ClaudeProcess>,
    session_id: String,
    generation: u64,
    sequence: u64,
    initialization: Option<Value>,
    capabilities: Vec<String>,
    events: Vec<EventEnvelope>,
    terminal_error: Option<AdapterError>,
    turn_id: Option<String>,
    stream: ClaudeStream,
    permissions: Permissions,
}

impl ClaudeAdapter {
    pub fn new(launch: ClaudeLaunch, spec: StartSpec) -> Self {
        Self {
            launch,
            spec,
            startup_timeout: Duration::from_secs(60),
            control_timeout: Duration::from_secs(2),
            process: None,
            session_id: String::new(),
            generation: 0,
            sequence: 0,
            initialization: None,
            capabilities: Vec::new(),
            events: Vec::new(),
            terminal_error: None,
            turn_id: None,
            stream: ClaudeStream::default(),
            permissions: Permissions::default(),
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

    pub fn capabilities(&self) -> &[String] {
        &self.capabilities
    }

    fn connect(&mut self, flag: &str, id: String) -> Result<String, AdapterError> {
        if self.process.is_some() {
            return Err(adapter_error(
                "already_running",
                "Claude session is already running",
                false,
            ));
        }
        if self.spec.provider != ProviderId::Claude || id.trim().is_empty() {
            return Err(adapter_error(
                "invalid_session",
                "Claude requires a session identity",
                false,
            ));
        }
        self.events.clear();
        self.capabilities.clear();
        self.initialization = None;
        self.terminal_error = None;
        self.turn_id = None;
        self.stream = ClaudeStream::default();
        self.permissions = Permissions::default();
        self.generation = self.spec.generation;
        self.sequence = 0;
        self.session_id = id.clone();
        self.process = Some(ClaudeProcess::spawn(
            &self.launch,
            &self.spec.cwd,
            flag,
            &id,
        )?);
        let request_id = request_id();
        let outcome = self
            .write(&ClaudeOutbound::Initialize {
                request_id: request_id.clone(),
            })
            .and_then(|()| self.wait_for_control(&request_id, self.startup_timeout))
            .and_then(|reply| {
                if !reply["commands"].is_array() {
                    return Err(adapter_error(
                        "invalid_initialization",
                        "Claude initialization has no command catalog",
                        false,
                    ));
                }
                Ok(reply)
            });
        match outcome {
            Ok(reply) => {
                self.initialization = Some(reply);
                self.emit(ConversationEvent::Ready);
                Ok(id)
            }
            Err(error) => {
                self.shutdown()?;
                Err(error)
            }
        }
    }

    fn write(&mut self, frame: &ClaudeOutbound) -> Result<(), AdapterError> {
        self.process
            .as_mut()
            .ok_or_else(|| adapter_error("not_connected", "Claude process is unavailable", true))?
            .write(frame)
    }

    fn read(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, AdapterError> {
        self.process
            .as_mut()
            .ok_or_else(|| adapter_error("not_connected", "Claude process is unavailable", true))?
            .read(timeout)
    }

    fn wait_for_control(&mut self, id: &str, timeout: Duration) -> Result<Value, AdapterError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let Some(line) = self.read(remaining)? else {
                break;
            };
            let Some(frame) = self.decode(&line) else {
                continue;
            };
            if let ClaudeInbound::ControlResponse(reply) = &frame {
                if reply["response"]["request_id"] == id {
                    return control_result(&reply["response"]);
                }
            }
            self.route(frame)?;
        }
        Err(adapter_error(
            "timeout",
            "Claude did not answer the control request",
            true,
        ))
    }

    fn decode(&mut self, line: &[u8]) -> Option<ClaudeInbound> {
        match decode_line(line) {
            Ok(frame) => frame,
            Err(error) => {
                if self.initialization.is_some() {
                    self.emit(ConversationEvent::Error {
                        code: "invalid_frame".into(),
                        message: error.to_string(),
                        retryable: false,
                    });
                }
                None
            }
        }
    }

    fn route(&mut self, frame: ClaudeInbound) -> Result<(), AdapterError> {
        if let ClaudeInbound::System(frame) = &frame {
            if frame["subtype"] == "init" {
                self.observe_system(frame)?;
            }
        }
        if self.initialization.is_none() {
            return Ok(());
        }
        match frame {
            ClaudeInbound::Assistant(frame) => {
                let turn_id = self.message_turn(&frame);
                for event in self.stream.assistant(&frame, &turn_id) {
                    self.emit(event);
                }
            }
            ClaudeInbound::StreamEvent(frame) => {
                let turn_id = self.message_turn(&frame);
                if let Some(event) = self.stream.partial(&frame, &turn_id) {
                    self.emit(event);
                }
            }
            ClaudeInbound::User(frame) => {
                for event in tool_results(&frame) {
                    if let ConversationEvent::ToolEnded { tool_id, .. } = &event {
                        for resolution in self.permissions.confirm_tool_result(tool_id) {
                            self.emit(resolution);
                        }
                    }
                    self.emit(event);
                }
            }
            ClaudeInbound::Result(frame) => self.finish_turn(&frame),
            ClaudeInbound::ControlRequest(request) => {
                let id = request.request_id.clone();
                if self.permissions.remember(&id) {
                    match ToolRequest::parse(request) {
                        Ok(request) => {
                            let meta = self.emit(request.event());
                            self.permissions
                                .insert(request, meta, self.turn_id.as_deref());
                        }
                        Err(message) => self.reject_control_request(id, message)?,
                    }
                }
            }
            ClaudeInbound::ControlCancel(id) => {
                if let Some(event) = self.permissions.cancel(&id) {
                    self.emit(event);
                }
            }
            // Existing hooks run inside the CLI. Their notifications never create
            // a pending UI request. A live can_use_tool frame must still be answered.
            _ => {}
        }
        Ok(())
    }

    fn observe_system(&mut self, frame: &Value) -> Result<(), AdapterError> {
        if frame["session_id"] != self.session_id {
            return Err(adapter_error(
                "session_mismatch",
                "Claude reported a different session ID",
                false,
            ));
        }
        if let Some(capabilities) = frame["capabilities"].as_array() {
            self.capabilities = capabilities
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        }
        Ok(())
    }

    fn message_turn(&mut self, frame: &Value) -> String {
        if let Some(parent) = frame["parent_tool_use_id"].as_str() {
            return parent.into();
        }
        self.turn_id.clone().unwrap_or_else(|| self.begin_turn())
    }

    fn begin_turn(&mut self) -> String {
        let turn_id = Uuid::new_v4().to_string();
        self.turn_id = Some(turn_id.clone());
        self.emit(ConversationEvent::TurnStarted {
            turn_id: turn_id.clone(),
        });
        turn_id
    }

    fn finish_turn(&mut self, frame: &Value) {
        let Some(turn_id) = self.turn_id.take() else {
            return;
        };
        self.stream = ClaudeStream::default();
        for resolution in self.permissions.expire_root(&turn_id) {
            self.emit(resolution);
        }
        let reason = if frame["is_error"] == true {
            TurnEndReason::Failed
        } else {
            TurnEndReason::Completed
        };
        let usage = &frame["usage"];
        if let (Some(input_tokens), Some(output_tokens)) = (
            usage["input_tokens"].as_u64(),
            usage["output_tokens"].as_u64(),
        ) {
            self.emit(ConversationEvent::UsageUpdated {
                input_tokens,
                output_tokens,
            });
        }
        self.emit(ConversationEvent::TurnEnded { turn_id, reason });
    }

    fn emit(&mut self, event: ConversationEvent) -> EventMeta {
        self.sequence += 1;
        let meta = EventMeta {
            provider: ProviderId::Claude,
            card_id: self.spec.card_id.clone(),
            session_id: self.session_id.clone(),
            generation: self.generation,
            sequence: self.sequence,
        };
        self.events.push(EventEnvelope {
            meta: meta.clone(),
            event,
        });
        meta
    }

    fn reject_control_request(
        &mut self,
        request_id: String,
        message: &str,
    ) -> Result<(), AdapterError> {
        let process = self
            .process
            .as_mut()
            .ok_or_else(|| adapter_error("not_connected", "Claude process is unavailable", true))?;
        process
            .queue_write(&ClaudeOutbound::ControlResponse {
                request_id,
                response: Err(message.into()),
            })
            .map(drop)
    }

    fn drain_before_answer(&mut self) -> Result<(), AdapterError> {
        self.events = self.poll(Duration::ZERO)?;
        Ok(())
    }

    fn respond(
        &mut self,
        id: &str,
        response: Value,
        outcome: RequestOutcome,
    ) -> Result<(), AdapterError> {
        // A failed write may have placed part of the JSON line on the pipe.
        self.permissions.mark_sent(id, outcome);
        let written = self.write(&ClaudeOutbound::ControlResponse {
            request_id: id.into(),
            response: Ok(response),
        });
        self.emit(resolved(id.into(), RequestOutcome::DeliveryUnknown));
        let message = match written {
            Ok(()) => "Claude has not confirmed the answer".into(),
            Err(error) => error.to_string(),
        };
        Err(adapter_error("delivery_unknown", message, false))
    }

    fn control(&mut self, request: Value) -> Result<(), AdapterError> {
        let request_id = request_id();
        self.write(&ClaudeOutbound::ControlRequest {
            request_id: request_id.clone(),
            request,
        })?;
        self.wait_for_control(&request_id, self.control_timeout)
            .map(drop)
    }
}

impl Adapter for ClaudeAdapter {
    fn set_generation(&mut self, generation: u64) {
        self.spec.generation = generation;
    }

    fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError> {
        if self.process.is_some() {
            return Err(adapter_error(
                "already_running",
                "Claude session is already running",
                false,
            ));
        }
        self.spec = spec;
        self.connect("--session-id", Uuid::new_v4().to_string())
    }

    fn resume(&mut self, session_id: String) -> Result<String, AdapterError> {
        self.shutdown()?;
        self.connect("--resume", session_id)
    }

    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError> {
        if !input.attachments.is_empty() {
            return Err(AdapterError::unsupported("attachments"));
        }
        if input.intent != SendIntent::NewTurn || self.turn_id.is_some() {
            return Err(AdapterError::unsupported(
                "sending while a Claude turn is active",
            ));
        }
        self.write(&ClaudeOutbound::User {
            session_id: self.session_id.clone(),
            content: input.text.clone(),
        })?;
        let turn_id = self.begin_turn();
        self.emit(ConversationEvent::MessageDone {
            turn_id: turn_id.clone(),
            item_id: format!("{turn_id}:user"),
            role: MessageRole::User,
            text: input.text,
        });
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
        self.drain_before_answer()?;
        let (reply, outcome) = self.permissions.action(id, meta)?.approval(decision)?;
        self.respond(id, reply, outcome)
    }

    fn answer_question(
        &mut self,
        meta: &EventMeta,
        id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        self.drain_before_answer()?;
        let reply = self.permissions.action(id, meta)?.question(answers)?;
        self.respond(id, reply, RequestOutcome::Answered)
    }

    fn cancel_question(&mut self, meta: &EventMeta, id: &str) -> Result<(), AdapterError> {
        self.drain_before_answer()?;
        let reply = self.permissions.action(id, meta)?.cancel_question()?;
        self.respond(id, reply, RequestOutcome::Cancelled)
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("interrupt"))
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        self.initialization
            .iter()
            .filter_map(|info| info["commands"].as_array())
            .flatten()
            .filter_map(|command| {
                Some(CommandDescriptor {
                    name: command["name"].as_str()?.into(),
                    description: command["description"].as_str().unwrap_or_default().into(),
                })
            })
            .collect()
    }

    fn set_model(&mut self, model: &str) -> Result<(), AdapterError> {
        self.control(json!({"subtype":"set_model","model":model}))
    }

    fn set_permission_mode(&mut self, mode: &str) -> Result<(), AdapterError> {
        self.control(json!({"subtype":"set_permission_mode","mode":mode}))
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        if let Some(process) = &mut self.process {
            process.shutdown()?;
            self.process = None;
        }
        self.events.clear();
        self.initialization = None;
        self.terminal_error = None;
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError> {
        if self.process.is_none() {
            return Ok(Vec::new());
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
            match self.read(remaining) {
                Ok(Some(line)) => {
                    if let Some(frame) = self.decode(&line) {
                        self.route(frame)?;
                    }
                }
                Ok(None) => break,
                Err(error) if self.events.is_empty() => return Err(error),
                Err(error) => {
                    self.terminal_error = Some(error);
                    break;
                }
            }
        }
        Ok(std::mem::take(&mut self.events))
    }
}

fn request_id() -> String {
    format!("req_{}", Uuid::new_v4().simple())
}

fn control_result(reply: &Value) -> Result<Value, AdapterError> {
    if reply["subtype"] == "error" {
        return Err(adapter_error(
            "control_rejected",
            reply["error"].as_str().unwrap_or_default(),
            false,
        ));
    }
    Ok(reply["response"].clone())
}
