use std::{
    collections::{HashSet, VecDeque},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::super::{
    Adapter, AdapterError, ApprovalDecision, CommandDescriptor, ConversationEvent, EventEnvelope,
    EventMeta, ProviderId, QuestionAnswer, RequestOutcome, SendDestination, SendInput, SendIntent,
    SendReceipt, StartSpec,
};
use super::{
    CodexLaunch, DELIVERY_UNKNOWN,
    process::{AppServer, failure},
    protocol::{CodexInbound, CodexOutbound, RequestId},
    requests::{Prompt, Requests, invalid_answer},
    settings::PermissionSettings,
    stream::{Stream, field},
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
    generation: Option<u64>,
    start_unconfirmed: bool,
    sequence: u64,
    initialization: Option<Value>,
    model: Option<String>,
    permissions: PermissionSettings,
    commands: Vec<CommandDescriptor>,
    models: Vec<String>,
    buffered: VecDeque<CodexInbound>,
    events: Vec<EventEnvelope>,
    stream: Stream,
    requests: Requests,
    unmapped: VecDeque<CodexInbound>,
    terminal_error: Option<AdapterError>,
}

impl CodexAdapter {
    pub(in crate::conversation) const PROFILE: crate::conversation::provider::ProviderProfile =
        crate::conversation::provider::ProviderProfile::new(
            ProviderId::Codex,
            "codex",
            false,
            false,
            ("fixture-skill", "运行示例技能"),
            Some(SendIntent::SteerCurrent),
            "Codex 支持向当前回合补充消息。",
            "Codex 不支持将消息排到下一回合。",
        );

    pub fn new(launch: CodexLaunch, spec: StartSpec) -> Self {
        Self {
            launch,
            spec,
            startup_timeout: Duration::from_secs(10),
            control_timeout: Duration::from_secs(2),
            process: None,
            next_rpc: 0,
            session_id: None,
            generation: None,
            start_unconfirmed: false,
            sequence: 0,
            initialization: None,
            model: None,
            permissions: PermissionSettings::default(),
            commands: Vec::new(),
            models: Vec::new(),
            buffered: VecDeque::new(),
            events: Vec::new(),
            stream: Stream::default(),
            requests: Requests::default(),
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
        let generation = match self.generation {
            Some(previous) => {
                self.spec
                    .generation
                    .max(previous.checked_add(1).ok_or_else(|| {
                        failure(
                            "generation_exhausted",
                            "Codex run generation exhausted",
                            false,
                        )
                    })?)
            }
            None => self.spec.generation,
        };
        self.next_rpc = 0;
        self.sequence = 0;
        self.process = Some(AppServer::spawn(&self.launch, &self.spec.cwd)?);
        match self.handshake(expected) {
            Ok((thread_id, history)) => {
                self.session_id = Some(thread_id.clone());
                self.generation = Some(generation);
                self.emit(ConversationEvent::Ready);
                if let Some(event) = self.stream.restore(&history) {
                    self.emit(event);
                }
                Ok(thread_id)
            }
            Err(error) => {
                self.shutdown()?;
                Err(error)
            }
        }
    }

    fn handshake(&mut self, expected: Option<&str>) -> Result<(String, Value), AdapterError> {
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
        let mut params = json!({"cwd": self.cwd()?});
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        self.permissions.apply(&mut params, false);
        let method = if let Some(id) = expected {
            params["threadId"] = json!(id);
            "thread/resume"
        } else {
            "thread/start"
        };
        let mut reply = self.rpc(method, params, self.startup_timeout, "thread_timeout")?;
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
        let id = id.to_owned();
        Ok((id, reply["thread"]["turns"].take()))
    }

    fn cwd(&self) -> Result<&str, AdapterError> {
        self.spec.cwd.to_str().ok_or_else(|| {
            failure(
                "invalid_cwd",
                "Codex requires a Unicode working directory",
                false,
            )
        })
    }

    fn request(&mut self, method: &str, params: Value) -> Result<RequestId, AdapterError> {
        self.next_rpc += 1;
        let id = RequestId::Number(self.next_rpc);
        self.write(&CodexOutbound::Request {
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

    pub fn refresh_catalogs(&mut self) -> Result<(), AdapterError> {
        self.thread()?;
        self.drain_available()?;
        let mut ids = Vec::new();
        let mut cursors = HashSet::new();
        let mut cursor = Value::Null;
        loop {
            let params = if cursor.is_null() {
                json!({})
            } else {
                json!({"cursor":cursor})
            };
            let page = self.rpc(
                "model/list",
                params,
                self.control_timeout,
                "catalog_timeout",
            )?;
            for model in catalog_entries(&page, "data")? {
                if model["hidden"] != true {
                    ids.push(field(model, "model")?.to_owned());
                }
            }
            cursor = page["nextCursor"].clone();
            match cursor.as_str() {
                None if cursor.is_null() => break,
                Some(next) if cursors.insert(next.to_owned()) && cursors.len() < 32 => {}
                _ => {
                    return Err(failure(
                        "invalid_catalog",
                        "Invalid model catalog pagination",
                        false,
                    ));
                }
            }
        }
        let params = json!({"cwds":[self.cwd()?]});
        let reply = self.rpc(
            "skills/list",
            params,
            self.control_timeout,
            "catalog_timeout",
        )?;
        let mut commands = Vec::new();
        for entry in catalog_entries(&reply, "data")? {
            for skill in catalog_entries(entry, "skills")? {
                if skill["enabled"] == true {
                    commands.push(CommandDescriptor {
                        name: field(skill, "name")?.into(),
                        description: field(skill, "description")?.into(),
                    });
                }
            }
        }
        self.models = ids;
        self.commands = commands;
        Ok(())
    }

    pub fn model_ids(&self) -> &[String] {
        &self.models
    }

    fn thread(&self) -> Result<&str, AdapterError> {
        self.session_id
            .as_deref()
            .ok_or_else(|| failure("not_running", "Codex thread is not ready", false))
    }

    fn start_turn(&mut self, thread: &str, input: Value) -> Result<SendReceipt, AdapterError> {
        if self.start_unconfirmed {
            return Err(failure(
                "turn_start_unconfirmed",
                "Waiting for the previous Codex turn identity",
                true,
            ));
        }
        if self.stream.root.is_some() {
            return Err(failure(
                "turn_running",
                "Codex already has an active turn",
                false,
            ));
        }
        let mut params = json!({"threadId":thread,"input":input});
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        self.permissions.apply(&mut params, true);
        let previous_starts = self.stream.turns_started;
        let result = self.rpc(
            "turn/start",
            params,
            self.control_timeout,
            "turn_start_unconfirmed",
        );
        self.start_unconfirmed = result
            .as_ref()
            .is_err_and(|error| error.code != "rpc_rejected")
            && self.stream.turns_started == previous_starts;
        let reply = result?;
        let Some(id) = reply["turn"]["id"].as_str().filter(|id| !id.is_empty()) else {
            self.start_unconfirmed = self.stream.turns_started == previous_starts;
            return Err(failure("invalid_turn", "Codex returned no turn ID", false));
        };
        if self.stream.root.as_deref().is_some_and(|root| root != id) {
            return Err(failure(
                "wrong_turn",
                "Codex started a different turn",
                false,
            ));
        }
        if let Some(event) = self.stream.begin(id) {
            self.emit(event);
        }
        Ok(SendReceipt {
            accepted: true,
            destination: SendDestination::NewTurn,
        })
    }

    fn steer_turn(&mut self, thread: &str, input: Value) -> Result<SendReceipt, AdapterError> {
        let turn =
            self.stream.root.clone().ok_or_else(|| {
                failure("no_active_turn", "There is no Codex turn to steer", false)
            })?;
        let params = json!({"threadId":thread,"expectedTurnId":turn,"input":input});
        let reply = self.rpc(
            "turn/steer",
            params,
            self.control_timeout,
            "steer_unconfirmed",
        )?;
        if reply["turnId"] != turn {
            return Err(failure(
                "steer_unconfirmed",
                "Codex did not confirm the expected turn",
                false,
            ));
        }
        Ok(SendReceipt {
            accepted: true,
            destination: SendDestination::CurrentTurn,
        })
    }

    fn interrupt_turn(&mut self, thread: &str, turn: &str) -> Result<(), AdapterError> {
        let id = self.request("turn/interrupt", json!({"threadId":thread,"turnId":turn}))?;
        let deadline = Instant::now() + self.control_timeout;
        let mut reason = "Codex did not confirm that the turn ended".to_owned();
        while !self.stream.completed_turns.contains(turn) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Some(frame) = self.read(remaining)? else {
                return Err(failure("stop_unconfirmed", reason, true));
            };
            match frame {
                CodexInbound::Response {
                    id: reply, error, ..
                } if reply == id => {
                    if let Some(error) = error {
                        reason = format!("Codex rejected turn/interrupt: {error}");
                    }
                }
                other => self.route(other)?,
            }
            if Instant::now() >= deadline && !self.stream.completed_turns.contains(turn) {
                return Err(failure("stop_unconfirmed", reason, true));
            }
        }
        Ok(())
    }

    /// Recent provider frames without a shared conversation projection.
    pub fn take_unmapped_frames(&mut self) -> Vec<CodexInbound> {
        self.unmapped.drain(..).collect()
    }

    fn route(&mut self, frame: CodexInbound) -> Result<(), AdapterError> {
        let Some(thread) = self.session_id.as_deref() else {
            return Ok(());
        };
        match frame {
            CodexInbound::ServerRequest { id, method, params } => {
                return self.reverse_request(id, method, params);
            }
            CodexInbound::Notification {
                ref method,
                ref params,
            } if params["threadId"].as_str() == Some(thread) => {
                if method == "serverRequest/resolved" {
                    let id = RequestId::from_wire(&params["requestId"])
                        .map_err(|error| failure("invalid_frame", error, false))?;
                    if let Some(event) = self.requests.resolve(id) {
                        self.emit(event);
                    }
                    return Ok(());
                }
                let events = self.stream.notification(thread, method, params)?;
                let completed = events
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find_map(|event| match event {
                        ConversationEvent::TurnEnded { turn_id, .. } => Some(turn_id.as_str()),
                        _ => None,
                    });
                let resolutions = if let Some(turn) = completed {
                    self.requests.finish(turn, None)
                } else if method == "item/completed" {
                    self.requests.finish(
                        field(params, "turnId")?,
                        Some(field(&params["item"], "id")?),
                    )
                } else {
                    Vec::new()
                };
                for event in resolutions {
                    self.emit(event);
                }
                if let Some(events) = events {
                    for event in events {
                        if matches!(&event, ConversationEvent::TurnStarted { .. }) {
                            self.start_unconfirmed = false;
                        }
                        self.emit(event);
                    }
                    return Ok(());
                }
            }
            _ => {}
        }
        if self.unmapped.len() == MAX_UNMAPPED_FRAMES {
            self.unmapped.pop_front();
        }
        self.unmapped.push_back(frame);
        Ok(())
    }

    fn reverse_request(
        &mut self,
        id: RequestId,
        method: String,
        params: Value,
    ) -> Result<(), AdapterError> {
        if !self.requests.observe(&id) {
            return Ok(());
        }
        if params["threadId"]
            .as_str()
            .is_some_and(|thread| Some(thread) != self.session_id.as_deref())
            || params["turnId"]
                .as_str()
                .is_some_and(|turn| self.stream.completed_turns.contains(turn))
            || params["itemId"]
                .as_str()
                .is_some_and(|item| self.stream.completed_items.contains(item))
        {
            return self.reply_error(id, -32000, "Codex request is no longer active");
        }
        match Prompt::parse(&method, &params) {
            Ok(prompt) => {
                let event = prompt.event(&id, &params);
                if let Some(meta) = self.emit(event) {
                    self.requests.register(id, &params, prompt, meta);
                }
                Ok(())
            }
            Err(error) => {
                let code = if error.code == "unsupported" {
                    -32601
                } else {
                    -32602
                };
                self.reply_error(id, code, &error.message)?;
                if matches!(
                    method.as_str(),
                    "item/tool/requestUserInput" | "mcpServer/elicitation/request"
                ) {
                    self.emit(ConversationEvent::Error {
                        code: error.code,
                        message: error.message,
                        retryable: false,
                    });
                }
                Ok(())
            }
        }
    }

    fn reply_error(&self, id: RequestId, code: i64, message: &str) -> Result<(), AdapterError> {
        self.write(&CodexOutbound::ErrorResponse {
            id,
            code,
            message: message.into(),
        })
    }

    fn answer_request(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        prepare: impl FnOnce(&Prompt) -> Result<(Value, RequestOutcome), AdapterError>,
    ) -> Result<(), AdapterError> {
        // An answer from a previous run must not touch the new pipe.
        self.requests.for_answer(
            meta,
            request_id,
            self.generation.unwrap_or(self.spec.generation),
        )?;
        self.drain_available()?;
        let request = self.requests.for_answer(
            meta,
            request_id,
            self.generation.unwrap_or(self.spec.generation),
        )?;
        let (result, outcome) = prepare(&request.prompt)?;
        request.sent = Some(outcome);
        let id = request.id.clone();
        self.write(&CodexOutbound::Response { id, result })?;
        Err(failure(
            DELIVERY_UNKNOWN,
            "Waiting for Codex to confirm the response",
            false,
        ))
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

    fn emit(&mut self, event: ConversationEvent) -> Option<EventMeta> {
        let session_id = self.session_id.as_ref()?;
        self.sequence += 1;
        let meta = EventMeta {
            provider: ProviderId::Codex,
            card_id: self.spec.card_id.clone(),
            session_id: session_id.clone(),
            generation: self.generation.unwrap_or(self.spec.generation),
            sequence: self.sequence,
        };
        self.events.push(EventEnvelope {
            meta: meta.clone(),
            event,
        });
        Some(meta)
    }

    fn drain_available(&mut self) -> Result<(), AdapterError> {
        for _ in 0..MAX_POLL_FRAMES {
            let frame = match self.buffered.pop_front() {
                Some(frame) => Some(frame),
                None => self.read(Duration::ZERO)?,
            };
            let Some(frame) = frame else {
                break;
            };
            self.route(frame)?;
        }
        Ok(())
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

    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError> {
        if input.intent == SendIntent::QueueNext {
            return Err(AdapterError::unsupported("Codex 当前不支持排队"));
        }
        if !input.attachments.is_empty() {
            return Err(AdapterError::unsupported("Codex attachments"));
        }
        if input.text.trim().is_empty() {
            return Err(failure(
                "invalid_input",
                "Codex requires non-empty input",
                false,
            ));
        }
        let thread = self.thread()?.to_owned();
        self.drain_available()?;
        let content = json!([{"type":"text","text":input.text,"text_elements":[]}]);
        if input.intent == SendIntent::SteerCurrent {
            self.steer_turn(&thread, content)
        } else {
            self.start_turn(&thread, content)
        }
    }

    fn answer_approval(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), AdapterError> {
        self.answer_request(meta, request_id, |prompt| match prompt {
            Prompt::Approval(approval) => approval.answer(decision),
            _ => Err(invalid_answer("This Codex request is a question")),
        })
    }

    fn answer_question(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        self.answer_request(meta, request_id, |prompt| match prompt {
            Prompt::Question(questions) => {
                Ok((questions.answer(&answers)?, RequestOutcome::Answered))
            }
            _ => Err(invalid_answer("This Codex request is an approval")),
        })
    }

    fn cancel_question(&mut self, meta: &EventMeta, request_id: &str) -> Result<(), AdapterError> {
        self.answer_request(meta, request_id, |prompt| match prompt {
            Prompt::Question(questions) => Ok((questions.cancel()?, RequestOutcome::Cancelled)),
            _ => Err(invalid_answer("This Codex request is an approval")),
        })
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        let Some(thread) = self.session_id.clone() else {
            return Ok(());
        };
        self.drain_available()?;
        if let Some(turn) = self.stream.root.clone() {
            self.interrupt_turn(&thread, &turn)
        } else if self.start_unconfirmed {
            Err(failure(
                "stop_unconfirmed",
                "Codex has not reported the turn ID",
                true,
            ))
        } else {
            Ok(())
        }
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        self.commands.clone()
    }

    fn set_model(&mut self, model: &str) -> Result<(), AdapterError> {
        if model.trim().is_empty() {
            return Err(failure("invalid_model", "Expected a model id", false));
        }
        self.model = Some(model.into());
        Ok(())
    }

    fn set_permission_mode(&mut self, mode: &str) -> Result<(), AdapterError> {
        if mode == "default" && self.session_id.is_some() {
            return Err(AdapterError::unsupported(
                "Restart the Codex thread to restore its default permissions",
            ));
        }
        self.permissions = PermissionSettings::parse(mode)?;
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        if let Some(process) = self.process.as_mut() {
            process.shutdown()?;
        }
        self.process = None;
        self.session_id = None;
        self.initialization = None;
        self.start_unconfirmed = false;
        self.models.clear();
        self.commands.clear();
        self.buffered.clear();
        self.events.clear();
        self.stream = Stream::default();
        self.requests = Requests::default();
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

fn catalog_entries<'a>(value: &'a Value, field: &str) -> Result<&'a [Value], AdapterError> {
    value[field].as_array().map(Vec::as_slice).ok_or_else(|| {
        failure(
            "invalid_catalog",
            format!("Codex omitted catalog {field}"),
            false,
        )
    })
}
