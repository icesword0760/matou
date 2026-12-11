use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    INITIALIZE, SESSION_EVENT, SESSION_PROMPT, SESSION_QUERY, SESSION_QUERY_COMPLETED,
    SESSION_RESUME, SESSION_STATUS, SESSION_WAIT, SHUTDOWN, SUBAGENT_FINISHED, SUBAGENT_STARTED,
};
use super::{
    content_text,
    launch::{DshLaunch, DshProcess, failure},
    protocol::{DshInbound, DshOutbound, RequestId},
};
use crate::conversation::{
    Adapter, AdapterError, ApprovalDecision, ApprovalOption, ApprovalOptionKind, CommandDescriptor,
    ConversationEvent, EventEnvelope, EventMeta, ProviderId, Question, QuestionAnswer,
    QuestionOption, RequestOutcome, SendDestination, SendInput, SendIntent, SendReceipt, StartSpec,
};

const MAX_POLL_WAIT: Duration = Duration::from_millis(100);
const MAX_POLL_FRAMES: usize = 64;
const SUPPORTED_COMMANDS: [(&str, &str); 4] = [
    ("/compact", "Compact the DSH session"),
    ("/permission", "Change the DSH permission preset"),
    ("/plan", "Change the DSH plan mode"),
    ("/goal", "Manage the DSH goal"),
];

struct PendingDshRequest {
    wire_id: RequestId,
    meta: EventMeta,
    kind: PendingDshKind,
}

enum PendingDshKind {
    Approval,
    Question {
        options: HashMap<String, HashMap<String, String>>,
    },
}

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
    pending: HashMap<String, PendingDshRequest>,
}

impl DshAdapter {
    pub(in crate::conversation) const PROFILE: crate::conversation::provider::ProviderProfile =
        crate::conversation::provider::ProviderProfile::new(
            ProviderId::Dsh,
            "dsh",
            false,
            true,
            ("compact", "Compact the DSH session"),
            None,
            "DSH 当前回合结束后才能发送草稿。",
            "DSH 不支持将消息排到下一回合。",
        );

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
            pending: HashMap::new(),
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
            return Err(failure(
                "already_running",
                "DSH SDK is already running",
                false,
            ));
        }
        if self.spec.provider != ProviderId::Dsh {
            return Err(failure(
                "wrong_identity",
                "DSH adapter received another provider",
                false,
            ));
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
        self.pending.clear();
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
            .ok_or_else(|| {
                failure(
                    "invalid_cwd",
                    "DSH requires a Unicode working directory",
                    false,
                )
            })?;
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
        self.next_rpc = self.next_rpc.checked_add(1).ok_or_else(|| {
            failure(
                "request_id_exhausted",
                "DSH RPC request ids exhausted",
                false,
            )
        })?;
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
                return Err(failure(
                    timeout_code,
                    format!("DSH {method} timed out"),
                    true,
                ));
            }
            let frame = match self.buffered.pop_front() {
                Some(frame) => frame,
                None => match self.read(remaining)? {
                    Some(frame) => frame,
                    // `read` caps each wait at the poll slice, so an empty
                    // slice only means "keep waiting", not "request timed out".
                    None => continue,
                },
            };
            match frame {
                DshInbound::Response {
                    id: response_id,
                    result,
                    error,
                } if response_id == id => {
                    if let Some(error) = error {
                        let message = error["message"].as_str().unwrap_or("DSH RPC rejected");
                        return Err(failure(
                            "rpc_rejected",
                            format!("{method}: {message}"),
                            false,
                        ));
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
                super::USER_QUESTION_CANCELLED => self.map_question_cancelled(params, method),
                _ => {
                    self.diagnostics
                        .push_back(DshInbound::Notification { method, params });
                    Ok(())
                }
            },
            DshInbound::ServerRequest { id, method, params } => {
                self.handle_server_request(id, method, params)
            }
            other => {
                self.diagnostics.push_back(other);
                Ok(())
            }
        }
    }

    fn handle_server_request(
        &mut self,
        wire_id: RequestId,
        method: String,
        params: Value,
    ) -> Result<(), AdapterError> {
        let request_id = params["requestId"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| request_id_string(&wire_id));
        if self.pending.contains_key(&request_id) {
            self.write(&DshOutbound::ErrorResponse {
                id: wire_id,
                code: -32600,
                message: "duplicate DSH request id".into(),
            })?;
            return Ok(());
        }
        if params["sessionId"].as_str() != self.session_id.as_deref() {
            self.write(&DshOutbound::ErrorResponse {
                id: wire_id.clone(),
                code: -32000,
                message: "DSH request targets another session".into(),
            })?;
            self.diagnostics.push_back(DshInbound::ServerRequest {
                id: wire_id,
                method,
                params,
            });
            return Ok(());
        }
        match method.as_str() {
            super::APPROVAL_REQUEST => {
                let Some(meta) = self.emit(ConversationEvent::ApprovalRequested {
                    tool_id: params["callId"].as_str().map(str::to_owned),
                    request_id: request_id.clone(),
                    tool: params["toolName"].as_str().unwrap_or("DSH tool").into(),
                    input: params.clone(),
                    options: vec![
                        ApprovalOption {
                            id: "allowed-once".into(),
                            label: "Allow once".into(),
                            kind: ApprovalOptionKind::Allow,
                        },
                        ApprovalOption {
                            id: "rejected".into(),
                            label: "Reject".into(),
                            kind: ApprovalOptionKind::Deny,
                        },
                        ApprovalOption {
                            id: "cancelled".into(),
                            label: "Cancel".into(),
                            kind: ApprovalOptionKind::Cancel,
                        },
                    ],
                    supports_updated_input: false,
                }) else {
                    return Ok(());
                };
                self.pending.insert(
                    request_id,
                    PendingDshRequest {
                        wire_id,
                        meta,
                        kind: PendingDshKind::Approval,
                    },
                );
            }
            super::USER_QUESTION_ASK => {
                let Some(raw_questions) = params["questions"].as_array() else {
                    self.write(&DshOutbound::ErrorResponse {
                        id: wire_id,
                        code: -32602,
                        message: "questions must be an array".into(),
                    })?;
                    return Ok(());
                };
                let mut questions = Vec::with_capacity(raw_questions.len());
                let mut option_map = HashMap::new();
                for raw in raw_questions {
                    let Some(id) = raw["id"].as_str().filter(|id| !id.is_empty()) else {
                        self.write(&DshOutbound::ErrorResponse {
                            id: wire_id,
                            code: -32602,
                            message: "question id is required".into(),
                        })?;
                        return Ok(());
                    };
                    let mut options = Vec::new();
                    let mut labels = HashMap::new();
                    for option in raw["options"].as_array().into_iter().flatten() {
                        let Some(label) = option["label"].as_str() else {
                            continue;
                        };
                        labels.insert(label.to_owned(), label.to_owned());
                        labels.insert(label.to_ascii_lowercase(), label.to_owned());
                        options.push(QuestionOption {
                            id: label.to_ascii_lowercase(),
                            label: label.to_owned(),
                        });
                    }
                    option_map.insert(id.to_owned(), labels);
                    questions.push(Question {
                        id: id.into(),
                        prompt: raw["question"].as_str().unwrap_or_default().into(),
                        options,
                        multiple: raw["multiSelect"].as_bool().unwrap_or(false),
                        allow_free_text: true,
                        required: true,
                    });
                }
                let Some(meta) = self.emit(ConversationEvent::QuestionRequested {
                    tool_id: None,
                    request_id: request_id.clone(),
                    questions,
                    cancel_supported: true,
                }) else {
                    return Ok(());
                };
                self.pending.insert(
                    request_id,
                    PendingDshRequest {
                        wire_id,
                        meta,
                        kind: PendingDshKind::Question {
                            options: option_map,
                        },
                    },
                );
            }
            _ => {
                self.write(&DshOutbound::ErrorResponse {
                    id: wire_id.clone(),
                    code: -32601,
                    message: format!("unknown DSH request method {method}"),
                })?;
                self.diagnostics.push_back(DshInbound::ServerRequest {
                    id: wire_id,
                    method,
                    params,
                });
            }
        }
        Ok(())
    }

    fn map_question_cancelled(
        &mut self,
        params: Value,
        method: String,
    ) -> Result<(), AdapterError> {
        let Some(request_id) = params["requestId"].as_str() else {
            self.diagnostics
                .push_back(DshInbound::Notification { method, params });
            return Ok(());
        };
        if self.pending.remove(request_id).is_none() {
            self.diagnostics
                .push_back(DshInbound::Notification { method, params });
            return Ok(());
        }
        self.emit(ConversationEvent::RequestResolved {
            request_id: request_id.into(),
            outcome: RequestOutcome::Cancelled,
        });
        Ok(())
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
            self.diagnostics
                .push_back(DshInbound::Notification { method, params });
            return Ok(());
        };
        let source_seq = event["seq"].as_u64().unwrap_or(0);
        if source_seq != 0 {
            if source_seq <= self.source_seq {
                self.diagnostics
                    .push_back(DshInbound::Notification { method, params });
                return Ok(());
            }
            self.source_seq = source_seq;
        }
        let data = &event["data"];
        if let Some(usage) = assistant_usage(kind, data) {
            self.emit(usage);
        }
        match kind {
            "turn/start" => {
                let turn_id = turn_id(data, source_seq);
                self.active_turn = Some(turn_id.clone());
                self.emit(ConversationEvent::TurnStarted { turn_id });
            }
            "turn/end" => {
                let detail = data["reason"]["error"]["message"]
                    .as_str()
                    .or_else(|| data["reason"]["failure"]["message"].as_str())
                    .or_else(|| data["reason"]["reason"]["message"].as_str())
                    .map(str::to_owned);
                if let Some((code, message, retryable)) = turn_end_error(data) {
                    self.emit(ConversationEvent::Error {
                        code,
                        message,
                        retryable,
                    });
                }
                let turn_id = if data["turn"].is_null() {
                    self.active_turn
                        .clone()
                        .unwrap_or_else(|| turn_id(data, source_seq))
                } else {
                    turn_id(data, source_seq)
                };
                if self.active_turn.as_deref() == Some(&turn_id) {
                    self.active_turn = None;
                }
                self.emit(ConversationEvent::TurnEnded {
                    detail,
                    turn_id,
                    reason: turn_end_reason(data),
                });
            }
            "compaction/end" => {
                self.emit(ConversationEvent::CompactionBoundary);
            }
            "user/message" => {
                let role = if dsh_user_message(data) {
                    crate::conversation::MessageRole::User
                } else {
                    // DSH uses the same wire event for user-visible text and
                    // injected context. Keep the latter in the diagnostic
                    // stream so it cannot become a user bubble in the UI.
                    crate::conversation::MessageRole::System
                };
                self.emit_message(data, source_seq, role)
            }
            "assistant/message" => self.emit_message(
                data,
                source_seq,
                crate::conversation::MessageRole::Assistant,
            ),
            "tool/call" => {
                let call_id = string_field(data, "callId", source_seq);
                let input = data["arguments"]
                    .as_str()
                    .and_then(|raw| serde_json::from_str(raw).ok())
                    .unwrap_or_else(|| data["arguments"].clone());
                self.emit(ConversationEvent::ToolStarted {
                    activity: None,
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
            _ => self
                .diagnostics
                .push_back(DshInbound::Notification { method, params }),
        }
        Ok(())
    }

    fn emit_message(
        &mut self,
        data: &Value,
        source_seq: u64,
        role: crate::conversation::MessageRole,
    ) {
        let message = data["message"]
            .as_object()
            .map_or(data, |_| &data["message"]);
        let text = content_text(&message["content"]);
        let item_id = message["id"]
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
            Some("running") => self
                .diagnostics
                .push_back(DshInbound::Notification { method, params }),
            Some("idle") => {
                if let Some(turn_id) = self.active_turn.take() {
                    self.emit(ConversationEvent::TurnEnded {
                        detail: None,
                        turn_id,
                        reason: crate::conversation::TurnEndReason::Completed,
                    });
                }
            }
            _ => self
                .diagnostics
                .push_back(DshInbound::Notification { method, params }),
        }
        Ok(())
    }

    fn map_query_completed(&mut self, params: Value, method: String) -> Result<(), AdapterError> {
        if self.session_matches(&params, &method).is_none() {
            return Ok(());
        }
        let Some(text) = params["finalResponse"].as_str() else {
            self.diagnostics
                .push_back(DshInbound::Notification { method, params });
            return Ok(());
        };
        if text.is_empty() {
            return Ok(());
        }
        let command_id = params["commandId"].as_str().unwrap_or("query");
        self.emit(ConversationEvent::MessageDone {
            turn_id: self
                .active_turn
                .clone()
                .unwrap_or_else(|| format!("query-{command_id}")),
            item_id: command_id.into(),
            role: crate::conversation::MessageRole::Assistant,
            text: text.into(),
        });
        Ok(())
    }

    fn map_subagent_started(&mut self, params: Value, method: String) -> Result<(), AdapterError> {
        if params["parentSessionId"].as_str() != self.session_id.as_deref() {
            self.diagnostics
                .push_back(DshInbound::Notification { method, params });
            return Ok(());
        }
        let task_id = params["childSessionId"]
            .as_str()
            .unwrap_or("subagent")
            .to_owned();
        self.emit(ConversationEvent::BackgroundTaskStarted {
            task_id,
            parent_turn_id: self
                .active_turn
                .clone()
                .unwrap_or_else(|| "subagent".into()),
        });
        Ok(())
    }

    fn map_subagent_finished(&mut self, params: Value, method: String) -> Result<(), AdapterError> {
        if params["parentSessionId"].as_str() != self.session_id.as_deref() {
            self.diagnostics
                .push_back(DshInbound::Notification { method, params });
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
            task_id: params["childSessionId"]
                .as_str()
                .unwrap_or("subagent")
                .into(),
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
            return Err(failure(
                "invalid_input",
                "DSH query requires non-empty input",
                false,
            ));
        }
        let command = text.split_whitespace().next().unwrap_or_default();
        if !SUPPORTED_COMMANDS.iter().any(|(name, _)| *name == command) {
            return Err(AdapterError::unsupported("DSH command is not supported"));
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

    fn emit(&mut self, event: ConversationEvent) -> Option<EventMeta> {
        let Some(session_id) = self.session_id.clone() else {
            return None;
        };
        self.sequence += 1;
        let meta = EventMeta {
            provider: ProviderId::Dsh,
            card_id: self.spec.card_id.clone(),
            session_id,
            generation: self.generation.unwrap_or(self.spec.generation),
            sequence: self.sequence,
        };
        self.events.push(EventEnvelope {
            meta: meta.clone(),
            event,
        });
        Some(meta)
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
            return Err(failure(
                "already_running",
                "DSH SDK is already running",
                false,
            ));
        }
        self.spec = spec;
        self.generation = Some(self.spec.generation);
        self.connect(None)
    }

    fn resume(&mut self, session_id: String) -> Result<String, AdapterError> {
        let generation = match self.generation {
            Some(previous) => previous
                .checked_add(1)
                .ok_or_else(|| failure("generation_exhausted", "DSH generation exhausted", false))?
                .max(self.spec.generation),
            None => self.spec.generation,
        };
        self.generation = Some(generation);
        self.close_process()?;
        self.connect(Some(&session_id))
    }

    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError> {
        if input.intent != SendIntent::NewTurn {
            return Err(AdapterError::unsupported(
                "DSH SDK has no steer or queue method",
            ));
        }
        if input.text.trim().is_empty() {
            return Err(failure(
                "invalid_input",
                "DSH requires non-empty input",
                false,
            ));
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
            return Err(failure(
                "invalid_response",
                "DSH prompt omitted messageId",
                false,
            ));
        }
        Ok(SendReceipt {
            accepted: true,
            destination: SendDestination::NewTurn,
        })
    }

    fn answer_approval(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), AdapterError> {
        let Some(pending) = self.pending.remove(request_id) else {
            return Err(failure(
                "request_not_pending",
                "DSH approval is no longer pending",
                false,
            ));
        };
        if pending.meta != *meta || !matches!(pending.kind, PendingDshKind::Approval) {
            self.pending.insert(request_id.into(), pending);
            return Err(failure(
                "request_not_pending",
                "DSH approval identity is stale",
                false,
            ));
        }
        let outcome = match decision {
            ApprovalDecision::Allow { .. } => "allowed-once",
            ApprovalDecision::Deny { .. } => "rejected",
            ApprovalDecision::Cancel => "cancelled",
        };
        self.write(&DshOutbound::Response {
            id: pending.wire_id,
            result: json!({"outcome": outcome}),
        })?;
        self.emit(ConversationEvent::RequestResolved {
            request_id: request_id.into(),
            outcome: RequestOutcome::DeliveryUnknown,
        });
        Err(failure(
            "delivery_unknown",
            "DSH has no response acknowledgement",
            false,
        ))
    }

    fn answer_question(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        let Some(pending) = self.pending.remove(request_id) else {
            return Err(failure(
                "request_not_pending",
                "DSH question is no longer pending",
                false,
            ));
        };
        let PendingDshKind::Question { options } = &pending.kind else {
            self.pending.insert(request_id.into(), pending);
            return Err(failure(
                "wrong_request_kind",
                "DSH request is not a question",
                false,
            ));
        };
        if pending.meta != *meta || answers.len() != options.len() {
            self.pending.insert(request_id.into(), pending);
            return Err(failure(
                "invalid_answer",
                "DSH requires one answer for every question id",
                false,
            ));
        }
        let mut seen = std::collections::HashSet::new();
        let mut wire_answers = Vec::with_capacity(answers.len());
        for answer in answers {
            let Some(question_options) = options.get(&answer.question_id) else {
                self.pending.insert(request_id.into(), pending);
                return Err(failure(
                    "invalid_answer",
                    "DSH answer contains an unknown question id",
                    false,
                ));
            };
            if !seen.insert(answer.question_id.clone()) {
                self.pending.insert(request_id.into(), pending);
                return Err(failure(
                    "invalid_answer",
                    "DSH answer repeats a question id",
                    false,
                ));
            }
            let mut selected = Vec::new();
            for selected_id in answer.selected_option_ids {
                let Some(label) = question_options.get(&selected_id) else {
                    self.pending.insert(request_id.into(), pending);
                    return Err(failure(
                        "invalid_answer",
                        "DSH answer contains an unknown option id",
                        false,
                    ));
                };
                selected.push(label.clone());
            }
            let mut value = json!({"id": answer.question_id, "selected": selected});
            if let Some(custom) = answer.free_text {
                value["custom"] = json!(custom);
            }
            wire_answers.push(value);
        }
        self.write(&DshOutbound::Response {
            id: pending.wire_id,
            result: json!({"answers": wire_answers}),
        })?;
        self.emit(ConversationEvent::RequestResolved {
            request_id: request_id.into(),
            outcome: RequestOutcome::DeliveryUnknown,
        });
        Err(failure(
            "delivery_unknown",
            "DSH has no response acknowledgement",
            false,
        ))
    }

    fn cancel_question(&mut self, meta: &EventMeta, request_id: &str) -> Result<(), AdapterError> {
        let Some(pending) = self.pending.remove(request_id) else {
            return Err(failure(
                "request_not_pending",
                "DSH question is no longer pending",
                false,
            ));
        };
        if pending.meta != *meta || !matches!(pending.kind, PendingDshKind::Question { .. }) {
            self.pending.insert(request_id.into(), pending);
            return Err(failure(
                "request_not_pending",
                "DSH question identity is stale",
                false,
            ));
        }
        self.write(&DshOutbound::Response {
            id: pending.wire_id,
            result: json!({"cancelled": true}),
        })?;
        self.emit(ConversationEvent::RequestResolved {
            request_id: request_id.into(),
            outcome: RequestOutcome::DeliveryUnknown,
        });
        Err(failure(
            "delivery_unknown",
            "DSH has no response acknowledgement",
            false,
        ))
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        self.close_process()
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        SUPPORTED_COMMANDS
            .into_iter()
            .map(|(name, description)| CommandDescriptor {
                name: name.into(),
                description: description.into(),
            })
            .collect()
    }

    fn set_model(&mut self, _model: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported(
            "DSH model is fixed during initialize",
        ))
    }

    fn set_permission_mode(&mut self, _mode: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported(
            "DSH permissions are controlled by approval requests",
        ))
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        if self.process.is_some() && self.session_id.is_some() {
            let _ = self.rpc(
                SHUTDOWN,
                Value::Null,
                self.control_timeout,
                "shutdown_timeout",
            );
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

fn request_id_string(id: &RequestId) -> String {
    match id {
        RequestId::Number(value) => value.to_string(),
        RequestId::Text(value) => value.clone(),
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

/// The SDK settles each model call with one sample. Cache reads and writes
/// are disjoint input buckets; reasoning is already part of outputTokens.
fn assistant_usage(kind: &str, data: &Value) -> Option<ConversationEvent> {
    let settled_usage = match kind {
        "assistant/message" => data.get("usage"),
        "assistant/attempt" => None,
        _ => return None,
    };
    let usage = settled_usage.or_else(|| {
        data["stream"]
            .as_array()?
            .iter()
            .rev()
            .find(|record| record["type"] == "chunk" && record["chunk"]["type"] == "usage")
            .and_then(|record| record["chunk"].get("usage"))
    })?;
    let mut input_tokens = usage["inputTokens"].as_u64()?;
    for field in ["cacheReadTokens", "cacheWriteTokens"] {
        if let Some(count) = usage.get(field) {
            input_tokens = input_tokens.checked_add(count.as_u64()?)?;
        }
    }
    Some(ConversationEvent::UsageUpdated {
        input_tokens,
        output_tokens: usage["outputTokens"].as_u64()?,
    })
}

fn turn_end_reason(data: &Value) -> crate::conversation::TurnEndReason {
    match data["reason"]["kind"].as_str() {
        Some("completed") => crate::conversation::TurnEndReason::Completed,
        Some("aborted" | "interrupted") => crate::conversation::TurnEndReason::Interrupted,
        _ => crate::conversation::TurnEndReason::Failed,
    }
}

fn turn_end_error(data: &Value) -> Option<(String, String, bool)> {
    match data["reason"]["kind"].as_str() {
        Some("completed" | "aborted" | "interrupted") => None,
        _ => {
            let code = data["reason"]["error"]["code"]
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or("turn_failed")
                .to_owned();
            let message = data["reason"]["error"]["message"]
                .as_str()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    data["reason"]["failure"]["message"]
                        .as_str()
                        .filter(|value| !value.trim().is_empty())
                })
                .unwrap_or("DSH 回合失败")
                .to_owned();
            let retryable = matches!(
                code.as_str(),
                "rate_limited" | "timeout" | "temporarily_unavailable"
            );
            Some((code, message, retryable))
        }
    }
}

fn dsh_user_message(data: &Value) -> bool {
    let message = data["message"].as_object().map_or(data, |_| &data["message"]);
    message["source"]["kind"].as_str() == Some("user")
        || data["source"]["kind"].as_str() == Some("user")
}
