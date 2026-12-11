use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use uuid::Uuid;

use super::super::{
    Adapter, AdapterError, ApprovalDecision, CommandDescriptor, ConversationEvent, EventEnvelope,
    EventMeta, MessageRole, ProviderId, QuestionAnswer, RequestOutcome, SendDestination, SendInput,
    SendIntent, SendReceipt, StartSpec, TurnEndReason,
};
use super::{
    ClaudeLaunch,
    activity::BackgroundTasks,
    permissions::{Permissions, ToolRequest, resolved},
    process::{ClaudeProcess, adapter_error},
    protocol::{ClaudeInbound, ClaudeOutbound, decode_line},
    turn::{ClaudeStream, tool_results},
};
use crate::subscription_service::SessionSubscriptions;

const MAX_POLL_WAIT: Duration = Duration::from_millis(100);
const MAX_POLL_FRAMES: usize = 128;

pub struct ClaudeAdapter {
    launch: ClaudeLaunch,
    // A managed Claude launch may hold account-router leases. Keep them alive
    // for the complete adapter lifetime instead of dropping them after spawn.
    _subscriptions: Option<SessionSubscriptions>,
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
    sources: HashSet<String>,
    background: BackgroundTasks,
    session_busy: Option<bool>,
    last_turn_id: Option<String>,
    completed_turns: Vec<String>,
    deferred_end: Option<ConversationEvent>,
    interrupting_turn: Option<String>,
}

impl ClaudeAdapter {
    pub(in crate::conversation) const PROFILE: crate::conversation::provider::ProviderProfile =
        crate::conversation::provider::ProviderProfile::new(
            ProviderId::Claude,
            "claude-code",
            true,
            true,
            ("fixture-compact", "模拟整理会话上下文"),
            None,
            "Claude 当前回合结束后才能发送草稿。",
            "Claude 不支持将消息排到下一回合。",
        );

    pub fn new(launch: ClaudeLaunch, spec: StartSpec) -> Self {
        Self::new_with_subscriptions(launch, spec, None)
    }

    pub(crate) fn new_with_subscriptions(
        launch: ClaudeLaunch,
        spec: StartSpec,
        subscriptions: Option<SessionSubscriptions>,
    ) -> Self {
        Self {
            launch,
            _subscriptions: subscriptions,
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
            sources: HashSet::new(),
            background: BackgroundTasks::default(),
            session_busy: None,
            last_turn_id: None,
            completed_turns: Vec::new(),
            deferred_end: None,
            interrupting_turn: None,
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
        self.sources.clear();
        self.background = BackgroundTasks::default();
        self.session_busy = None;
        self.last_turn_id = None;
        self.completed_turns.clear();
        self.deferred_end = None;
        self.interrupting_turn = None;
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
            .and_then(|()| self.wait_for_control(&request_id, self.startup_timeout, None))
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

    fn wait_for_control(
        &mut self,
        id: &str,
        timeout: Duration,
        ending_turn: Option<&str>,
    ) -> Result<Value, AdapterError> {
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
            if ending_turn.is_some_and(|turn| self.turn_id.as_deref() != Some(turn)) {
                return Ok(Value::Null);
            }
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
        if !self.accept_source(&frame) {
            return Ok(());
        }
        match frame {
            ClaudeInbound::System(frame) => self.observe_activity(&frame),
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
            ClaudeInbound::User(frame) if frame["isReplay"] != true => {
                for event in tool_results(&frame) {
                    if let ConversationEvent::ToolEnded { tool_id, .. } = &event {
                        for resolution in self.permissions.confirm_tool_result(tool_id) {
                            self.emit(resolution);
                        }
                    }
                    self.emit(event);
                }
            }
            ClaudeInbound::Result(frame) if frame["parent_tool_use_id"].is_null() => {
                self.finish_turn(&frame)
            }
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

    fn accept_source(&mut self, frame: &ClaudeInbound) -> bool {
        let raw = match frame {
            ClaudeInbound::System(frame)
            | ClaudeInbound::Assistant(frame)
            | ClaudeInbound::User(frame)
            | ClaudeInbound::Result(frame)
            | ClaudeInbound::StreamEvent(frame) => frame,
            _ => return true,
        };
        if raw["session_id"]
            .as_str()
            .is_some_and(|id| id != self.session_id)
        {
            return false;
        }
        raw["uuid"]
            .as_str()
            .is_none_or(|id| self.sources.insert(id.into()))
    }

    fn observe_activity(&mut self, frame: &Value) {
        if frame["subtype"] == "session_state_changed" {
            match frame["state"].as_str() {
                Some("idle") => {
                    self.session_busy = Some(false);
                    self.release_deferred_end();
                    self.expire_completed_turns();
                }
                Some("running" | "requires_action") => self.session_busy = Some(true),
                _ => {}
            }
        } else if let Some(event) = self.background.observe(frame, self.last_turn_id.as_deref()) {
            self.emit(event);
            if !self.background.is_empty() {
                self.release_deferred_end();
            }
            self.expire_completed_turns();
        }
    }

    fn release_deferred_end(&mut self) {
        if let Some(event) = self.deferred_end.take() {
            self.emit(event);
        }
    }

    fn expire_completed_turns(&mut self) {
        if self.background.is_empty() && self.session_busy != Some(true) {
            for turn in std::mem::take(&mut self.completed_turns) {
                for resolution in self.permissions.expire_root(&turn) {
                    self.emit(resolution);
                }
            }
        }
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
        self.release_deferred_end();
        if self.session_busy == Some(false) {
            self.session_busy = None;
        }
        let turn_id = Uuid::new_v4().to_string();
        self.turn_id = Some(turn_id.clone());
        self.last_turn_id = Some(turn_id.clone());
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
        let interrupted = self.interrupting_turn.take().as_deref() == Some(&turn_id);
        let reason = if interrupted {
            TurnEndReason::Interrupted
        } else if frame["is_error"] == true {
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
        self.completed_turns.push(turn_id.clone());
        let detail = (reason == TurnEndReason::Failed)
            .then(|| {
                frame["errors"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .find(|text| !text.trim().is_empty())
                    .map(str::to_owned)
            })
            .flatten();
        let event = ConversationEvent::TurnEnded {
            turn_id,
            reason,
            detail,
        };
        // The root result can precede the first task notification. Keep the
        // worker busy until a lifecycle frame accounts for that work or the
        // provider explicitly reports idle.
        if self.background.is_empty() && self.session_busy == Some(true) {
            self.deferred_end = Some(event);
        } else {
            self.emit(event);
        }
        self.expire_completed_turns();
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
        self.wait_for_control(&request_id, self.control_timeout, None)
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
        let generation = if self.session_id.is_empty() {
            self.spec.generation
        } else {
            self.generation
                .checked_add(1)
                .ok_or_else(|| {
                    adapter_error(
                        "invalid_generation",
                        "Claude session generation exhausted",
                        false,
                    )
                })?
                .max(self.spec.generation)
        };
        self.shutdown()?;
        let expired = std::mem::take(&mut self.events);
        self.spec.generation = generation;
        let result = self.connect("--resume", session_id);
        self.events.splice(0..0, expired);
        result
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
        if self.process.is_none() {
            return Ok(());
        }
        let active_turn = self.turn_id.clone();
        let request_id = request_id();
        self.write(&ClaudeOutbound::Interrupt {
            request_id: request_id.clone(),
        })?;
        self.interrupting_turn = active_turn.clone();
        let result =
            self.wait_for_control(&request_id, self.control_timeout, active_turn.as_deref());
        if result.is_err() {
            self.interrupting_turn = None;
        }
        result.map(drop).map_err(|error| {
            if error.code == "timeout" {
                adapter_error(
                    "stop_unconfirmed",
                    "Claude did not confirm the interrupt",
                    true,
                )
            } else {
                error
            }
        })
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
        self.events = self.permissions.expire_all();
        self.initialization = None;
        self.terminal_error = None;
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError> {
        if self.process.is_none() {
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
