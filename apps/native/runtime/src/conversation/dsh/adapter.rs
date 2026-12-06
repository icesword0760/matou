use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use uuid::Uuid;

use super::{INITIALIZE, SESSION_EVENT, SESSION_PROMPT, SESSION_QUERY, SESSION_QUERY_COMPLETED,
    SESSION_RESUME, SESSION_STATUS, SESSION_WAIT, SHUTDOWN, SUBAGENT_FINISHED, SUBAGENT_STARTED};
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
    active_turn: Option<String>,
    source_seq: u64,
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
            active_turn: None,
            source_seq: 0,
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
        self.active_turn = None;
        if expected.is_none() {
            self.source_seq = 0;
        }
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
        match frame {
            DshInbound::Notification { method, params } => match method.as_str() {
                SESSION_EVENT => self.map_session_event(params, method),
                SESSION_STATUS => self.map_status(params, method),
                SESSION_QUERY_COMPLETED => self.map_query_completed(params, method),
                SUBAGENT_STARTED => self.map_subagent_started(params, method),
                SUBAGENT_FINISHED => self.map_subagent_finished(params, method),
                _ => {
                    self.diagnostics.push_back(DshInbound::Notification { method, params });
                    Ok(())
                }
            },
            other => {
                self.diagnostics.push_back(other);
                Ok(())
            }
        }
    }

    fn session_matches(&mut self, params: &Value, frame_method: &str) -> Option<String> {
        let session_id = params["sessionId"].as_str()?.to_owned();
        if self.session_id.as_deref() != Some(session_id.as_str()) {
            self.diagnostics.push_back(DshInbound::Notification {
                method: frame_method.into(),
                params: params.clone(),
            });
            return None;
        }
        Some(session_id)
    }

    fn map_session_event(&mut self, params: Value, method: String) -> Result<(), AdapterError> {
        if self.session_matches(&params, &method).is_none() {
            return Ok(());
        }
        let event = &params["event"];
        let Some(kind) = event["type"].as_str() else {
            self.diagnostics.push_back(DshInbound::Notification { method, params });
            return Ok(());
        };
        let source_seq = event["seq"].as_u64().unwrap_or(0);
        if source_seq != 0 {
            if source_seq <= self.source_seq {
                self.diagnostics.push_back(DshInbound::Notification { method, params });
                return Ok(());
            }
            self.source_seq = source_seq;
        }
        let data = &event["data"];
        match kind {
            "turn/start" => {
                let turn_id = turn_id(data, source_seq);
                self.active_turn = Some(turn_id.clone());
                self.emit(ConversationEvent::TurnStarted { turn_id });
            }
            "turn/end" => {
                let turn_id = turn_id(data, source_seq);
                let turn_id = self.active_turn.take().unwrap_or(turn_id);
                self.emit(ConversationEvent::TurnEnded {
                    turn_id,
                    reason: turn_end_reason(data),
                });
            }
            "user/message" => self.emit_message(data, source_seq, crate::conversation::MessageRole::User),
            "assistant/message" => self.emit_message(data, source_seq, crate::conversation::MessageRole::Assistant),
            "tool/call" => {
                let call_id = string_field(data, "callId", source_seq);
                let input = data["arguments"].as_str()
                    .and_then(|raw| serde_json::from_str(raw).ok())
                    .unwrap_or_else(|| data["arguments"].clone());
                self.emit(ConversationEvent::ToolStarted {
                    tool_id: call_id.clone(),
                    item_id: call_id,
                    name: data["name"].as_str().unwrap_or("tool").to_owned(),
                    input,
                });
            }
            "tool/result" => {
                let message = &data["message"];
                let tool_id = message["toolCallId"]
                    .as_str()
                    .or_else(|| data["callId"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                let output = content_text(&message["content"]);
                if !output.is_empty() {
                    self.emit(ConversationEvent::ToolOutput {
                        tool_id: tool_id.clone(),
                        chunk: output,
                    });
                }
                self.emit(ConversationEvent::ToolEnded {
                    tool_id,
                    status: if data["error"].is_object() || message["isError"] == true {
                        crate::conversation::ToolStatus::Failed
                    } else {
                        crate::conversation::ToolStatus::Succeeded
                    },
                    output: Some(message["content"].clone()),
                });
            }
            _ => self.diagnostics.push_back(DshInbound::Notification { method, params }),
        }
        Ok(())
    }

    fn emit_message(&mut self, data: &Value, source_seq: u64, role: crate::conversation::MessageRole) {
        let text = content_text(&data["message"]["content"]);
        let item_id = data["message"]["id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("dsh-event-{source_seq}"));
        let turn_id = self
            .active_turn
            .clone()
            .unwrap_or_else(|| format!("dsh-turn-{source_seq}"));
        self.emit(ConversationEvent::MessageDone {
            turn_id,
            item_id,
            role,
            text,
        });
    }

    fn map_status(&mut self, params: Value, method: String) -> Result<(), AdapterError> {
        if self.session_matches(&params, &method).is_none() {
            return Ok(());
        }
        match params["status"].as_str() {
            Some("running") if self.active_turn.is_none() => {
                let turn_id = format!("dsh-status-{}", self.generation.unwrap_or(self.spec.generation));
                self.active_turn = Some(turn_id.clone());
                self.emit(ConversationEvent::TurnStarted { turn_id });
            }
            Some("idle") => {
                if let Some(turn_id) = self.active_turn.take() {
                    self.emit(ConversationEvent::TurnEnded {
                        turn_id,
                        reason: crate::conversation::TurnEndReason::Completed,
                    });
                }
            }
            _ => self.diagnostics.push_back(DshInbound::Notification { method, params }),
        }
        Ok(())
    }

    fn map_query_completed(&mut self, params: Value, method: String) -> Result<(), AdapterError> {
        if self.session_matches(&params, &method).is_none() {
            return Ok(());
        }
        let Some(text) = params["finalResponse"].as_str() else {
            self.diagnostics.push_back(DshInbound::Notification { method, params });
            return Ok(());
        };
        if text.is_empty() {
            return Ok(());
        }
        let command_id = params["commandId"].as_str().unwrap_or("query");
        self.emit(ConversationEvent::MessageDone {
            turn_id: self.active_turn.clone().unwrap_or_else(|| format!("query-{command_id}")),
            item_id: command_id.into(),
            role: crate::conversation::MessageRole::Assistant,
            text: text.into(),
        });
        Ok(())
    }

    fn map_subagent_started(&mut self, params: Value, method: String) -> Result<(), AdapterError> {
        if params["parentSessionId"].as_str() != self.session_id.as_deref() {
            self.diagnostics.push_back(DshInbound::Notification { method, params });
            return Ok(());
        }
        let task_id = params["childSessionId"].as_str().unwrap_or("subagent").to_owned();
        self.emit(ConversationEvent::BackgroundTaskStarted {
            task_id,
            parent_turn_id: self.active_turn.clone().unwrap_or_else(|| "subagent".into()),
        });
        Ok(())
    }

    fn map_subagent_finished(&mut self, params: Value, method: String) -> Result<(), AdapterError> {
        if params["parentSessionId"].as_str() != self.session_id.as_deref() {
            self.diagnostics.push_back(DshInbound::Notification { method, params });
            return Ok(());
        }
        let status = if params["status"].as_str() == Some("ok") {
            crate::conversation::ToolStatus::Succeeded
        } else if params["stopReason"]["kind"].as_str() == Some("aborted") {
            crate::conversation::ToolStatus::Cancelled
        } else {
            crate::conversation::ToolStatus::Failed
        };
        self.emit(ConversationEvent::BackgroundTaskEnded {
            task_id: params["childSessionId"].as_str().unwrap_or("subagent").into(),
            status,
        });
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

    pub fn query(&mut self, text: &str) -> Result<Value, AdapterError> {
        if text.trim().is_empty() {
            return Err(failure("invalid_input", "DSH query requires non-empty input", false));
        }
        let session_id = self
            .session_id
            .clone()
            .ok_or_else(|| failure("not_ready", "DSH session is not ready", false))?;
        self.rpc(
            SESSION_QUERY,
            json!({"sessionId": session_id, "contentBlocks": [{"type":"text", "text": text}]}),
            self.control_timeout,
            "query_timeout",
        )
    }

    pub fn wait(&mut self) -> Result<(), AdapterError> {
        let session_id = self
            .session_id
            .clone()
            .ok_or_else(|| failure("not_ready", "DSH session is not ready", false))?;
        self.rpc(
            SESSION_WAIT,
            json!({"sessionId": session_id}),
            self.control_timeout,
            "wait_timeout",
        )?;
        Ok(())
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

fn turn_id(data: &Value, source_seq: u64) -> String {
    data["turn"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| data["turn"].as_u64().map(|turn| turn.to_string()))
        .unwrap_or_else(|| format!("dsh-turn-{source_seq}"))
}

fn string_field(data: &Value, field: &str, source_seq: u64) -> String {
    data[field]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("dsh-item-{source_seq}"))
}

fn turn_end_reason(data: &Value) -> crate::conversation::TurnEndReason {
    match data["reason"]["kind"].as_str() {
        Some("completed") => crate::conversation::TurnEndReason::Completed,
        Some("aborted" | "interrupted") => crate::conversation::TurnEndReason::Interrupted,
        _ => crate::conversation::TurnEndReason::Failed,
    }
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| {
                if block["type"].as_str().is_none_or(|kind| kind == "text") {
                    block["text"].as_str()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}
