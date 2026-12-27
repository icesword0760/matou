use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use uuid::Uuid;

use super::super::{
    Adapter, AdapterError, ApprovalDecision, CheckedAction, CheckedOperation, CommandDescriptor,
    ConversationEvent, DispatchAck, EventEnvelope, EventMeta, MessageRole, ProviderId,
    QuestionAnswer, RequestOutcome, SendDestination, SendInput, SendIntent, SendReceipt, StartSpec,
    TurnEndReason,
};
use super::{
    ClaudeLaunch,
    activity::BackgroundTasks,
    permissions::{Permissions, ToolRequest, resolved},
    process::{ClaudeProcess, adapter_error},
    protocol::{ClaudeInbound, ClaudeOutbound, decode_line},
    turn::{ClaudeStream, tool_results},
};
use crate::conversation::launch::ClaudeSubscriptionLease;
use super::super::history::{ReplaySource, ResumeHistory};

const MAX_POLL_WAIT: Duration = Duration::from_millis(100);
const MAX_POLL_FRAMES: usize = 128;
const PERMISSION_FIELDS: [&str; 3] = ["permissionMode", "permission_mode", "current_permission_mode"];

#[path = "models.rs"]
mod models;
#[path = "compact.rs"]
mod compact;
#[path = "local.rs"]
mod local;
#[path = "skills.rs"]
mod skills;
#[path = "direct_images.rs"]
mod direct_images;
use direct_images::Images;

pub struct ClaudeAdapter {
    managed_launch: bool,
    branch: Option<(String, String)>,
    reserved_id: Option<Uuid>,
    local: local::Local,
    compaction: compact::Compaction,
    skills: skills::Skills,
    replay: Option<std::sync::mpsc::SyncSender<ResumeHistory>>,
    images: Images,
    menu: Option<models::Menu>,
    outcome: Option<(
        String,
        String,
        CheckedAction,
        crate::protocol::OperationOutcome,
    )>,
    launch: ClaudeLaunch,
    // A managed Claude launch may hold account-router leases. Keep them alive
    // for the complete adapter lifetime instead of dropping them after spawn.
    _subscriptions: Option<ClaudeSubscriptionLease>,
    spec: StartSpec,
    shutdown_signal: crate::conversation::ShutdownSignal,
    startup_timeout: Duration,
    control_timeout: Duration,
    process: Option<ClaudeProcess>,
    session_id: String,
    generation: u64,
    sequence: u64,
    initialization: Option<Value>,
    facts: Option<crate::conversation::restore::RestoreFacts>,
    permission: Option<crate::protocol::PermissionFact>,
    discovery: Option<std::sync::Arc<crate::protocol::Discovery>>,
    model_source: Option<String>,
    grant_revision: u64,
    permission_status_revision: Option<u64>,
    writes_revoked: bool,
    capabilities: Vec<String>,
    events: Vec<EventEnvelope>,
    terminal_error: Option<AdapterError>,
    turn_id: Option<String>,
    stream: ClaudeStream,
    permissions: Permissions,
    sources: HashSet<String>,
    sent_materials: HashSet<String>,
    background: BackgroundTasks,
    // Only a fresh session with no attempted work or uncertain writes qualifies.
    settings_only: bool,
    session_busy: Option<bool>,
    requires_action: bool,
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

    pub(crate) fn with_handoff(mut self, id: Option<Uuid>) -> Self {
        self.managed_launch = true;
        self.reserved_id = id;
        self
    }

    pub(crate) fn new_with_subscriptions(
        launch: ClaudeLaunch,
        spec: StartSpec,
        subscriptions: Option<ClaudeSubscriptionLease>,
    ) -> Self {
        Self {
            launch,
            managed_launch: false,
            branch: None,
            reserved_id: None,
            local: Default::default(),
            compaction: Default::default(),
            skills: Default::default(),
            replay: None,
            _subscriptions: subscriptions,
            spec,
            shutdown_signal: Default::default(),
            startup_timeout: Duration::from_secs(60),
            control_timeout: Duration::from_secs(2),
            process: None,
            session_id: String::new(),
            generation: 0,
            sequence: 0,
            initialization: None,
            facts: None,
            permission: None,
            discovery: None,
            model_source: None,
            grant_revision: 0,
            permission_status_revision: None,
            writes_revoked: false,
            images: Images::Off,
            menu: None,
            outcome: None,
            capabilities: Vec::new(),
            events: Vec::new(),
            terminal_error: None,
            turn_id: None,
            stream: ClaudeStream::default(),
            permissions: Permissions::default(),
            sources: HashSet::new(),
            sent_materials: HashSet::new(),
            background: BackgroundTasks::default(),
            settings_only: false,
            session_busy: None,
            requires_action: false,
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

    #[cfg(test)]
    pub(super) fn test_process(&mut self) -> &mut ClaudeProcess {
        self.process.as_mut().unwrap()
    }

    pub fn initialization(&self) -> Option<&Value> {
        self.initialization.as_ref()
    }

    // Only this connection's matched initialize response can grant model choices.
    pub(crate) fn model_source(&self) -> Option<&str> {
        self.model_source.as_deref()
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
        self.writes_revoked = false;
        self.permission = None;
        self.initialization = None;
        self.local = Default::default();
        self.compaction = Default::default();
        self.skills = Default::default();
        self.discovery = None;
        self.model_source = None;
        self.images = Images::Off;
        self.menu = None;
        self.outcome = None;
        self.terminal_error = None;
        self.turn_id = None;
        self.stream = ClaudeStream::default();
        self.permissions = Permissions::default();
        self.sources.clear();
        self.sent_materials.clear();
        self.background = BackgroundTasks::default();
        self.settings_only = flag == "--session-id";
        self.session_busy = None;
        self.requires_action = false;
        self.last_turn_id = None;
        self.completed_turns.clear();
        self.deferred_end = None;
        self.interrupting_turn = None;
        self.generation = self.spec.generation;
        self.sequence = 0;
        self.session_id = id.clone();
        // Read only on the provider worker, before the resumed process can
        // append live rows. Release the snapshot only with the matching Ready.
        let history = self.replay.take().filter(|_| flag == "--resume").map(|sender| {
            let root = crate::owner::claude_projects_for(&self.spec.cwd, &self.launch.env);
            let (source, compacted) = ReplaySource::claude(root.as_deref(), &self.spec.cwd, &id);
            self.compaction.just_compacted = compacted;
            (sender, source)
        });
        let mut launch = self.launch.clone();
        if let Some((source, through)) = self.branch.take() {
            if flag != "--session-id" || id == source {
                return Err(AdapterError::unsupported("Claude branch identity"));
            }
            launch.args.extend([
                "--resume".into(), source.into(), "--resume-session-at".into(),
                through.into(), "--fork-session".into(),
            ]);
        }
        self.process = Some(ClaudeProcess::spawn(&launch, &self.spec.cwd, flag, &id)?);
        self.process.as_ref().unwrap().register_reclaim(&self.shutdown_signal)
            .map_err(|error| adapter_error("stop_unconfirmed", error.to_string(), true))?;
        let request_id = request_id();
        let outcome = self
            .write(&ClaudeOutbound::Initialize {
                request_id: request_id.clone(),
            })
            .and_then(|()| self.wait_for_control_response(&request_id, self.startup_timeout, None))
            .and_then(|(response, early)| {
                let reply = control_result(&response)?;
                if response["subtype"] != "success" {
                    return Err(adapter_error("invalid_initialization", "Claude initialization unconfirmed", false));
                }
                if !reply["commands"].is_array() {
                    return Err(adapter_error(
                        "invalid_initialization",
                        "Claude initialization has no command catalog",
                        false,
                    ));
                }
                if reply["models"].is_array() {
                    self.model_source = Some(format!("claude:initialize:{request_id}"));
                }
                let has_initialize_mode = reply.get("current_permission_mode").is_some();
                self.permission = claude_permission(&reply, "current_permission_mode");
                self.facts = Some(crate::conversation::restore::RestoreFacts::claude(
                    id.clone(), &reply, &self.launch.args, self.permission,
                ));
                if flag == "--session-id" { self.arm_images(&reply); }
                self.local.initialize(&reply,flag=="--resume");
                self.compaction.initialize(&reply);
                self.skills.initialize(&reply);
                self.update_commands(&reply["commands"]);
                self.initialization = Some(reply);
                let ready = self.emit(ConversationEvent::Ready);
                if let Some((sender, source)) = history {
                    let _ = sender.try_send((ready, source));
                }
                for frame in early {
                    // A resumed session can replay an older init snapshot before
                    // the matched initialize response. Preserve its capabilities,
                    // but never let it replace the later permission readback.
                    let older_init = flag == "--resume" && has_initialize_mode && matches!(&frame,
                        ClaudeInbound::System(system) if system["subtype"] == "init"
                            && system.get("account").is_none());
                    let permission = self.permission;
                    let revoked = self.writes_revoked;
                    self.route(frame)?;
                    if older_init {
                        self.permission = permission;
                        self.writes_revoked = revoked;
                    }
                }
                Ok(())
            });
        if let Err(error) = outcome {
            self.shutdown()?;
            self.events.clear();
            return Err(error);
        }
        // With a project or subscription default there may be no --model.
        // Ask the running client for its applied selection before recording
        // the first restore snapshot. This is a local settings read, not a turn.
        if self.managed_launch
            && self.facts.as_ref().is_some_and(|f| f.model.is_none())
            && self.catalog_supported()
            && let Ok(model) = self.query_model()
            && let Some(facts) = self.facts.as_mut()
        {
            facts.model = Some(model);
        }
        Ok(id)
    }

    fn quarantine(&mut self) -> AdapterError {
        let error = adapter_error(
            "session_mismatch",
            "Claude reported a different session ID",
            false,
        );
        self.model_source = None;
        self.images = Images::Off;
        self.menu = None;
        self.outcome = None;
        self.terminal_error = Some(error.clone());
        error
    }

    fn write(&mut self, frame: &ClaudeOutbound) -> Result<(), AdapterError> {
        if let Some(error) = &self.terminal_error {
            return Err(error.clone());
        }
        self.process
            .as_mut()
            .ok_or_else(|| adapter_error("not_connected", "Claude process is unavailable", true))?
            .write(frame)
            .inspect_err(|_| self.settings_only = false)
    }

    fn read(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, AdapterError> {
        self.process
            .as_mut()
            .ok_or_else(|| adapter_error("not_connected", "Claude process is unavailable", true))?
            .read(timeout)
            .inspect_err(|_| self.permission = None)
    }

    fn wait_for_control(
        &mut self,
        id: &str,
        timeout: Duration,
        ending_turn: Option<&str>,
    ) -> Result<(Value, Vec<ClaudeInbound>), AdapterError> {
        let (response, early) = self.wait_for_control_response(id, timeout, ending_turn)?;
        Ok((control_result(&response)?, early))
    }

    // Keep a matched response separate from errors routing unrelated frames.
    fn wait_for_control_response(
        &mut self,
        id: &str,
        timeout: Duration,
        ending_turn: Option<&str>,
    ) -> Result<(Value, Vec<ClaudeInbound>), AdapterError> {
        self.receive_control_response(id, timeout, ending_turn)
            .inspect_err(|_| self.settings_only = false)
    }

    fn receive_control_response(
        &mut self,
        id: &str,
        timeout: Duration,
        ending_turn: Option<&str>,
    ) -> Result<(Value, Vec<ClaudeInbound>), AdapterError> {
        let mut early = Vec::new();
        let mut early_bytes = 0;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let wait = if self.initialization.is_none() {
                self.shutdown_signal.wait_slice(remaining)?
            } else {
                remaining
            };
            let Some(line) = self.read(wait)? else {
                continue;
            };
            let Some(frame) = self.decode(&line) else {
                continue;
            };
            if let ClaudeInbound::ControlResponse(mut reply) = frame {
                if reply["response"]["request_id"] == id {
                    if !self.matches_session(&reply["session_id"]) {
                        return Err(self.quarantine());
                    }
                    return Ok((reply["response"].take(), early));
                }
                self.skill_catalog_reply(&reply);
                continue;
            }
            if self.initialization.is_none() {
                // Validate identity immediately, but publish Ready before any
                // requests and preserve the order of requests and cancellations.
                if let ClaudeInbound::System(system) = &frame {
                    if system["subtype"] == "init" && system["session_id"] != self.session_id {
                        return Err(self.quarantine());
                    }
                }
                // Replayed history has no live turn to finish after Ready.
                if matches!(&frame, ClaudeInbound::Assistant(message) if message["isReplay"] == true)
                {
                    continue;
                }
                early_bytes += line.len();
                if early.len() >= MAX_POLL_FRAMES || early_bytes > 1024 * 1024 {
                    return Err(adapter_error(
                        "invalid_initialization",
                        "Too much input before Claude initialization",
                        false,
                    ));
                }
                early.push(frame);
                continue;
            }
            self.route(frame)?;
            if ending_turn.is_some_and(|turn| self.turn_id.as_deref() != Some(turn)) {
                return Ok((Value::Null, early));
            }
        }
        Err(adapter_error(
            "timeout",
            "Claude did not answer the control request",
            true,
        ))
    }

    fn matches_session(&self, session: &Value) -> bool {
        session.is_null() || session.as_str() == Some(self.session_id.as_str())
    }

    fn decode(&mut self, line: &[u8]) -> Option<ClaudeInbound> {
        match decode_line(line) {
            // The public decoder strips the optional envelope on these two
            // variants. Check it before accepting a request or its cancellation.
            Ok(Some(
                frame @ (ClaudeInbound::ControlRequest(_) | ClaudeInbound::ControlCancel(_)),
            )) => {
                let envelope: Value = serde_json::from_slice(line).ok()?;
                self.matches_session(&envelope["session_id"])
                    .then_some(frame)
            }
            Ok(frame) => frame,
            Err(error) => {
                self.settings_only = false;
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
            } else if frame["subtype"] == "status"
                && frame["parent_tool_use_id"].is_null()
                && frame["isReplay"] != true
                && frame["session_id"] != self.session_id
            {
                // Never import a foreign mode or any other foreign settings.
                if self.permission.take().is_some() {
                    self.writes_revoked = true;
                    self.invalidate_grants(false);
                }
                return Ok(());
            }
        }
        if !self.accept_source(&frame) || self.observe_prompt(&frame) {
            return Ok(());
        }
        match frame {
            ClaudeInbound::ControlResponse(frame) => self.skill_catalog_reply(&frame),
            ClaudeInbound::System(frame) => {
                if frame["session_id"] == self.session_id && frame["isReplay"] != true
                    && frame["parent_tool_use_id"].is_null()
                {
                    self.compaction.system(&frame);
                    if frame["subtype"] == "api_retry"
                        && let Some(turn) = self.turn_id.clone()
                    {
                        let retry = self.stream.retry(turn);
                        self.emit(retry);
                    }
                    if frame["subtype"] == "commands_changed" {
                        self.update_commands(&frame["commands"]);
                    }
                }
                self.observe_activity(&frame);
            }
            ClaudeInbound::Unknown(frame) if frame["type"] == "command_lifecycle"
                && frame["session_id"] == self.session_id && frame["isReplay"] != true
                && frame["parent_tool_use_id"].is_null() => {
                    self.local.lifecycle(&frame);
                    self.compaction.lifecycle(&frame);
                    self.skills.lifecycle(&frame);
                }
            ClaudeInbound::Unknown(frame) if frame["type"] == "tool_progress"
                && self.matches_session(&frame["session_id"])
                && frame["isReplay"] != true => {
                    if let Some(tool_id) = frame["tool_use_id"].as_str().filter(|id| !id.is_empty()) {
                        for resolution in self.permissions.confirm_tool_progress(tool_id) {
                            self.emit(resolution);
                        }
                        let elapsed = frame["elapsed_time_seconds"]
                            .as_f64()
                            .filter(|secs| secs.is_finite() && *secs >= 0.0)
                            .map(|secs| secs.floor() as u64);
                        if elapsed.is_some() {
                            self.emit(ConversationEvent::ToolUpdated {
                                tool_id: tool_id.to_owned(),
                                name: frame["tool_name"].as_str().map(str::to_owned),
                                input: None,
                                activity: Some(crate::conversation::ToolActivityMetadata {
                                    elapsed_seconds: elapsed,
                                    ..Default::default()
                                }),
                            });
                        }
                    }
                }
            // Local command notices are reported by the operation, never as
            // assistant replies that could also become the last copied answer.
            ClaudeInbound::Assistant(frame) if self.local.running()
                && frame.get("local_command_source").is_some() => self.observe_local(&frame),
            ClaudeInbound::Assistant(frame) if self.compaction.running()
                && frame.get("local_command_source").is_some() => {}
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
                    if self.skill_guard(&request)? { return Ok(()); }
                    if self.guard_prompt(&request)? { return Ok(()); }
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
        if !self.matches_session(&raw["session_id"]) {
            return false;
        }
        raw["uuid"]
            .as_str()
            .is_none_or(|id| self.sources.insert(id.into()))
    }

    fn observe_activity(&mut self, frame: &Value) {
        let has_mode = PERMISSION_FIELDS.iter().any(|key| frame.get(*key).is_some());
        let previous_permission = self.permission;
        if frame["session_id"] == self.session_id
            && frame["parent_tool_use_id"].is_null()
            && frame["isReplay"] != true
        {
            // SDKSystemMessage is a snapshot. SDKStatusMessage is a delta:
            // an omitted permissionMode carries no change, including status: null.
            if frame.get("account").is_some() {
                self.permission = None;
            } else if frame["subtype"] == "init"
                || (frame["subtype"] == "status" && has_mode)
            {
                self.permission = if self.writes_revoked {
                    None
                } else {
                    claude_permission(frame, "permissionMode")
                };
                if frame["subtype"] == "status" && self.permission.is_some() {
                    self.permission_status_revision = Some(self.grant_revision + 1);
                }
            }
            // A later status is evidence, not consent. In particular a mode
            // echo cannot undo account replacement or an unreadable snapshot.
            if frame.get("account").is_some()
                || (has_mode && self.permission.is_none())
                || previous_permission.is_some() && previous_permission != self.permission
            {
                self.writes_revoked = true;
            }
        }
        let models_changed = frame.get("models").is_some();
        if models_changed || previous_permission != self.permission
            || has_mode || frame.get("account").is_some()
        {
            self.invalidate_grants(models_changed);
        }
        self.observe_images(frame, crate::host::provider_model_discovery::direct_flash_images);
        if frame["subtype"] == "session_state_changed" {
            match frame["state"].as_str() {
                Some("idle") => {
                    self.session_busy = Some(false);
                    self.requires_action = false;
                    self.release_deferred_end();
                    self.expire_completed_turns();
                }
                Some("requires_action") => {
                    self.session_busy = Some(true);
                    self.requires_action = true;
                }
                Some("running") => {
                    self.session_busy = Some(true);
                    let leaving_action = std::mem::replace(&mut self.requires_action, false);
                    if leaving_action && self.permissions.all_pending_sent_cleanly() {
                        for resolution in self.permissions.confirm_all_sent() {
                            self.emit(resolution);
                        }
                    }
                }
                _ => {
                    self.requires_action = false;
                    self.settings_only = false;
                }
            }
        } else if let Some(event) = self.background.observe(frame, self.last_turn_id.as_deref()) {
            self.emit(event);
            if !self.background.is_empty() {
                self.release_deferred_end();
            }
            self.expire_completed_turns();
        }
    }

    fn change_permission(
        &mut self,
        op: &CheckedOperation,
        target: &str,
    ) -> Result<DispatchAck, AdapterError> {
        use crate::protocol::OperationOutcome;
        let id = request_id();
        self.invalidate_grants(false);
        let revision = self.grant_revision;
        let result = self.permission_exchange(&id, target, revision);
        self.writes_revoked = result.is_err();
        if result.is_err() {
            // A missing/malformed receipt is not evidence the previous mode survived.
            self.permission = None;
            self.settings_only = false;
        }
        if let Some(facts) = &mut self.facts {
            facts.permission = self.permission;
        }
        result?;
        self.outcome = Some((
            op.op_id().into(),
            op.source().into(),
            op.action().clone(),
            OperationOutcome::Applied,
        ));
        Ok(op.ack(true, Some(id)))
    }

    fn permission_exchange(
        &mut self,
        id: &str,
        target: &str,
        revision: u64,
    ) -> Result<(), AdapterError> {
        let unknown = || {
            adapter_error(
                "delivery_unknown",
                "Claude permission change unconfirmed",
                false,
            )
        };
        self.write(&ClaudeOutbound::ControlRequest {
            request_id: id.to_owned(),
            request: json!({"subtype":"set_permission_mode","mode":target}),
        })
        .map_err(|_| unknown())?;
        let (reply, _) = self
            .wait_for_control_response(id, self.control_timeout, None)
            .map_err(|_| unknown())?;
        if reply["subtype"] != "success" || reply["response"]["mode"] != target {
            return Err(unknown());
        }
        // Status may precede the matching response. Require one authoritative
        // delta and no intervening revocation, account or catalog replacement.
        let deadline = Instant::now() + self.control_timeout.min(Duration::from_secs(2));
        while self.grant_revision == revision && self.idle() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(unknown());
            }
            if let Some(line) = self.read(remaining)?
                && let Some(frame) = self.decode(&line)
            {
                self.route(frame)?;
            }
        }
        if !self.pump_frames(Duration::ZERO)?
            || !self.idle()
            || self.grant_revision != revision + 1
            || self.permission_status_revision != Some(self.grant_revision)
            || self
                .permission
                .and_then(|p| p.permission_mode_id(ProviderId::Claude))
                != Some(target)
        {
            return Err(unknown());
        }
        Ok(())
    }

    fn invalidate_grants(&mut self, models_changed: bool) {
        self.grant_revision += 1;
        self.outcome = None;
        if models_changed {
            self.model_source = None;
            self.menu = None;
        } else if let Some(menu) = &mut self.menu {
            // Status frames are not a model catalog. Keep the last readback
            // for display only until a fresh idle query grants new sources.
            menu.refresh_on_idle = true;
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
            return Err(self.quarantine());
        }
        if let Some(commands) = frame.get("slash_commands") {
            if self.turn_id.is_some() && frame["parent_tool_use_id"].is_null()
                && frame["isReplay"] != true && frame["isSidechain"] != true
                && frame["cwd"].as_str().is_some_and(|s|
                    crate::conversation::skill_file::same_path(&self.spec.cwd, s))
            {
                self.skills.loaded(&frame["plugins"]);
            }
            self.discovery = Some(super::super::composer::catalog::announced(
                commands.as_array().into_iter().flatten().filter_map(Value::as_str)
                    .map(|name| (name, crate::protocol::CommandSource::Session))
            ));
            self.reapply_commands();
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
        self.local.finish();
        if self.compaction.finish(frame, &self.session_id, interrupted) {
            self.emit(ConversationEvent::CompactionBoundary);
        }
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
        let meta = self.live_meta();
        self.events.push(EventEnvelope {
            meta: meta.clone(),
            event,
        });
        meta
    }

    pub(super) fn live_meta(&self) -> EventMeta {
        EventMeta {
            provider: ProviderId::Claude,
            card_id: self.spec.card_id.clone(),
            session_id: self.session_id.clone(),
            generation: self.generation,
            sequence: self.sequence,
        }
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

    // False means a backlog or terminal error may hide a pending request.
    fn pump_frames(&mut self, timeout: Duration) -> Result<bool, AdapterError> {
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
                Ok(None) => return Ok(true),
                Err(error) if self.events.is_empty() => return Err(error),
                Err(error) => {
                    self.terminal_error = Some(error);
                    break;
                }
            }
        }
        Ok(false)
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
        let written = self.write(&ClaudeOutbound::ControlResponse {
            request_id: id.into(),
            response: Ok(response),
        });
        self.permissions.mark_sent(id, outcome, written.is_ok());
        self.emit(resolved(id.into(), RequestOutcome::DeliveryUnknown));
        let message = match written {
            Ok(()) => "Claude has not confirmed the answer".into(),
            Err(error) => error.to_string(),
        };
        Err(adapter_error("delivery_unknown", message, false))
    }

    fn control(&mut self, request: Value) -> Result<(), AdapterError> {
        let id = request_id();
        self.write(&ClaudeOutbound::ControlRequest {
            request_id: id.clone(),
            request,
        })?;
        self.wait_for_control(&id, self.control_timeout, None)
            .map(drop)
    }
}

fn claude_permission(frame: &Value, field: &str) -> Option<crate::protocol::PermissionFact> {
    use crate::protocol::{ClaudeMode, PermissionFact};
    let mode = frame.get(field)?;
    // Hook fields are not authoritative on system messages.
    if PERMISSION_FIELDS
        .iter().any(|key| frame.get(*key).is_some_and(|value| value != mode))
    {
        return None;
    }
    Some(PermissionFact::Claude(match mode.as_str()? {
        "default" | "manual" => ClaudeMode::Default,
        "acceptEdits" => ClaudeMode::AcceptEdits,
        "plan" => ClaudeMode::Plan,
        "dontAsk" => ClaudeMode::DontAsk,
        "bypassPermissions" => ClaudeMode::BypassPermissions,
        "auto" => ClaudeMode::Auto,
        _ => return None,
    }))
}

impl Adapter for ClaudeAdapter {
    fn mcp_inventory(&mut self)->Option<Vec<crate::protocol::McpServer>>{
        if self.process.is_none() || !self.idle(){return None;}
        let id=request_id();
        self.write(&ClaudeOutbound::ControlRequest{request_id:id.clone(),request:json!({"subtype":"mcp_status"})}).ok()?;
        let (reply,_)=self.wait_for_control_response(&id,self.control_timeout,None).ok()?;
        if reply["subtype"]!="success"{return None;}
        Some(reply["response"]["mcpServers"].as_array()?.iter().filter_map(super::super::mcp_inventory::claude).collect())
    }
    fn skill_text(&mut self,name:&str,ticket:&str)->Option<String> {
        self.preview_skill(name,ticket)
    }
    fn reload_skills(&mut self)->bool {
        self.reload_local_skills().is_ok()
    }

    fn fork_from(&mut self, source: &str, through: &str) -> Result<(), AdapterError> {
        if self.process.is_some() || self.branch.is_some()
            || [source, through].iter().any(|value| uuid::Uuid::parse_str(value).is_err()) {
            return Err(AdapterError::unsupported("Unverified history boundary"));
        }
        self.branch = Some((source.to_owned(), through.to_owned()));
        Ok(())
    }

    fn subscribe_resume_history(&mut self) -> Option<std::sync::mpsc::Receiver<ResumeHistory>> {
        let (sender, inbox) = std::sync::mpsc::sync_channel(1);
        self.replay = Some(sender);
        Some(inbox)
    }
    fn set_shutdown_signal(&mut self, signal: crate::conversation::ShutdownSignal) {
        self.shutdown_signal = signal;
    }

    fn restore_facts(&self) -> Option<crate::conversation::restore::RestoreFacts> {
        let mut facts = self.facts.clone()?;
        if self.writes_revoked || facts.permission != self.permission_fact() {
            facts.permission = None;
        }
        Some(facts)
    }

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
        let id = self.reserved_id.take().unwrap_or_else(Uuid::new_v4);
        self.connect("--session-id", id.to_string())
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
        if !self.pump_frames(Duration::ZERO)? || self.writes_revoked {
            return Err(AdapterError::unsupported("Claude permission unconfirmed"));
        }
        if input.intent != SendIntent::NewTurn || self.turn_id.is_some() {
            return Err(AdapterError::unsupported(
                "sending while a Claude turn is active",
            ));
        }
        self.settings_only = false;
        self.write(&ClaudeOutbound::User {
            session_id: self.session_id.clone(),
            content: input.text.clone(),
        })?;
        self.compaction.just_compacted = false;
        if matches!(self.images, Images::AwaitUser) { self.images = Images::AwaitInit; }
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

    fn interrupt_before_close(&mut self) -> Result<(), AdapterError> {
        // A session-state notification is optional before the first turn.
        // Drain queued work before trusting the worker's idle snapshot.
        if self.initialization.is_some()
            && self.settings_only
            && self.idle()
            && matches!(self.pump_frames(Duration::ZERO), Ok(true))
            && self.settings_only
            && self.last_turn_id.is_none()
            && self.events.is_empty()
            && self.idle()
        {
            return Ok(());
        }
        self.interrupt()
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

    fn permission_fact(&self) -> Option<crate::protocol::PermissionFact> {
        if self.process.is_none() || self.terminal_error.is_some() {
            return None;
        }
        self.permission
    }

    fn discovery(&mut self, _: bool) -> Option<std::sync::Arc<crate::protocol::Discovery>> {
        self.terminal_error.is_none().then(|| self.discovery.clone()).flatten()
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        self.initialization
            .iter()
            .filter_map(|info| info["commands"].as_array())
            .flatten()
            .filter(|cmd| compact::visible(cmd))
            .filter_map(|command| {
                Some(CommandDescriptor {
                    name: command["name"].as_str()?.into(),
                    description: command["description"].as_str().unwrap_or_default().into(),
                })
            })
            .collect()
    }

    fn refresh_model_options(&mut self) -> Result<(), AdapterError> {
        self.query_model()?;
        self.menu
            .as_ref()
            .map(|_| ())
            .ok_or_else(|| AdapterError::unsupported("claude_model"))
    }
    fn model_options(&self) -> Option<crate::protocol::ModelOptions> {
        if self.process.is_none() || self.terminal_error.is_some() {
            return None;
        }
        Some(self.menu.as_ref()?.model.clone())
    }
    fn reasoning_options(&self) -> Option<crate::protocol::ModelOptions> {
        if self.process.is_none() || self.terminal_error.is_some() {
            return None;
        }
        self.menu.as_ref()?.effort.clone()
    }
    fn model_result(&self, op: &CheckedOperation) -> Option<crate::protocol::OperationOutcome> {
        if matches!(op.action(), CheckedAction::Skill { .. }) && op.source() == "mcp" {
            return if op.check_connection(&self.live_meta()).is_ok() {
                self.prompt_result(op)
            } else {
                Some(crate::protocol::OperationOutcome::Unknown)
            };
        }
        if matches!(
            op.action(),
            CheckedAction::SessionGoal { .. } | CheckedAction::ClaudeRename(_)
        ) {
            return self.local.outcome(op);
        }
        if matches!(op.action(), CheckedAction::ClaudeCompact { .. }) {
            return if op.check_connection(&self.live_meta()).is_ok() {
                self.compaction.outcome(op)
            } else {
                Some(crate::protocol::OperationOutcome::Unknown)
            };
        }
        Some(self.checked_result(op))
    }
    fn supports_compact(&self) -> bool {
        self.compaction.available() && !self.writes_revoked && self.permission.is_some()
            && self.process.is_some() && self.terminal_error.is_none()
    }
    fn supports_interrupt(&self) -> bool { true }
    fn material_scope(&self) -> String {
        match &self.images {
            Images::Granted(ticket) => format!("claude-flash-images:{ticket}:{}", self.grant_revision),
            _ => self.grant_revision.to_string(),
        }
    }
    fn supports_materials(&self) -> bool {
        !self.writes_revoked
    }
    fn workspace_input(&self) -> Option<crate::conversation::WorkspaceInput> {
        let facts = self.facts.as_ref()?;
        if self.writes_revoked || self.process.is_none() || self.terminal_error.is_some()
            || self.permission.is_none() || self.model_source.is_none()
            || facts.route.is_none() || facts.token_source.is_none()
            || facts.id != self.session_id || self.shutdown_signal.requested()
        {
            return None;
        }
        let flash_granted = matches!(self.images, Images::Granted(_));
        let model = self.menu.as_ref().map(|m| m.model.current.clone())
            .or_else(|| flash_granted.then(|| crate::host::provider_model_discovery::FLASH.to_owned()))?;
        let lower = model.to_ascii_lowercase();
        let known_text_only = lower.contains("deepseek-chat")
            || lower.contains("deepseek-reasoner")
            || lower.contains("deepseek-v3")
            || lower.contains("deepseek-r1")
            || lower.contains("deepseek-v4-pro")
            || lower.contains("o1-mini")
            || lower.contains("o3-mini")
            || lower.starts_with("qwq");
        let native_or_managed_vision = !known_text_only
            && (self._subscriptions.is_some()
                || lower.starts_with("claude-")
                || matches!(lower.as_str(), "sonnet" | "opus" | "haiku" | "default")
                || lower.contains("sonnet")
                || lower.contains("opus")
                || lower.contains("haiku"));
        let images = flash_granted || native_or_managed_vision;
        Some(crate::conversation::WorkspaceInput {
            session: self.session_id.clone(), label: model, images,
        })
    }

    fn execute_checked(&mut self, op: &CheckedOperation) -> Result<DispatchAck, AdapterError> {
        let unsupported = || AdapterError::unsupported("claude_model");
        op.check_connection(&self.live_meta())?;
        if self.process.is_none() || self.terminal_error.is_some() {
            return Err(unsupported());
        }
        if !self.pump_frames(Duration::ZERO)? { return Err(unsupported()); }
        if let CheckedAction::Turn { turn, guidance: None } = op.action() {
            op.check_connection(&self.live_meta())?;
            if op.source() != "turn" || self.turn_id.as_ref() != Some(turn)
                || self.permissions.has_pending() || !self.background.is_empty()
                || self.interrupting_turn.is_some()
            {
                return Err(AdapterError::unsupported("claude_turn"));
            }
            self.interrupt()?;
            // The control reply means the interrupt was received, not that
            // the worker has actually finished this turn.
            let deadline = Instant::now() + self.control_timeout;
            while self.turn_id.as_ref() == Some(turn) || self.deferred_end.is_some() {
                let wait = deadline.saturating_duration_since(Instant::now());
                if wait.is_zero() || self.permissions.has_pending() {
                    return Err(adapter_error("stop_unconfirmed", "Claude turn end unconfirmed", true));
                }
                if let Some(line) = self.read(wait)? && let Some(frame) = self.decode(&line) {
                    self.route(frame)?;
                }
            }
            return Ok(op.ack(true, Some(turn.clone())));
        }
        if self.writes_revoked
            || self.turn_id.is_some()
            || self.session_busy == Some(true)
            || self.permissions.has_pending()
            || !self.background.is_empty()
        {
            return Err(unsupported());
        }
        if matches!(op.action(), CheckedAction::ClaudeReloadPlugins) {
            return self.reload_plugins(op);
        }
        if let CheckedAction::ClaudeRename(title) = op.action() {
            return self.start_title(op, title);
        }
        if let CheckedAction::SessionGoal { choice, objective } = op.action() {
            return self.start_goal(op, *choice, objective);
        }
        if let CheckedAction::ClaudeCompact { summary } = op.action() {
            return self.start_compact(op, summary);
        }
        if let CheckedAction::Skill { name, version, text } = op.action() {
            return self.start_skill(op, name, version, text);
        }
        if let CheckedAction::Permission { from } = op.action() {
            let previous = self.permission_fact().ok_or_else(unsupported)?;
            op.check_target(&self.live_meta(), &self.material_scope(),
                &CheckedAction::Permission { from: previous })?;
            let (_, target) = from.plan_change(ProviderId::Claude).ok_or_else(unsupported)?;
            return self.change_permission(op, target);
        }
        if let CheckedAction::PermissionTarget { from, target } = op.action() {
            let previous = self.permission_fact().ok_or_else(unsupported)?;
            op.check_target(
                &self.live_meta(),
                &self.material_scope(),
                &CheckedAction::PermissionTarget {
                    from: previous,
                    target: target.clone(),
                },
            )?;
            let source = from
                .permission_mode_id(ProviderId::Claude)
                .ok_or_else(unsupported)?;
            if !from.allows_permission_transition(ProviderId::Claude, source, target) {
                return Err(unsupported());
            }
            return self.change_permission(op, target);
        }
        if matches!(op.action(), CheckedAction::NativeMaterials) {
            if self.sent_materials.contains(op.op_id()) {
                return Err(unsupported());
            }
            op.check_material_scope(&self.material_scope())?;
            let grant = op.material_grant_check()?;
            let content = op.material_blocks(&self.live_meta())?;
            let positions = op.image_positions(&content);
            // Preserve insertion order without putting binary payloads into the timeline.
            let mut display = String::new();
            for block in content.as_array().ok_or_else(unsupported)? {
                display.push_str(match block["type"].as_str() {
                    Some("text") => block["text"].as_str().ok_or_else(unsupported)?,
                    Some("image") => "[图片]",
                    Some("document") => "[文档]",
                    _ => return Err(unsupported()),
                });
            }
            // Loading attachments can take longer than the initial grant check.
            if !self.pump_frames(Duration::ZERO)? || self.writes_revoked || !self.idle() {
                return Err(unsupported());
            }
            op.check_material_scope(&self.material_scope())?;
            if !grant() { return Err(unsupported()); }
            let closing = self.shutdown_signal.clone();
            let receipt = self.process.as_mut().ok_or_else(unsupported)?.queue_guarded(
                &ClaudeOutbound::UserBlocks {
                    session_id: self.session_id.clone(),
                    content,
                },
                Some(Box::new(move || !closing.requested() && grant())),
            )?;
            self.settings_only = false;
            self.sent_materials.insert(op.op_id().into());
            ClaudeProcess::wait_for_write(receipt).map_err(|_| {
                adapter_error(
                    "delivery_unknown",
                    "Claude message delivery unconfirmed",
                    false,
                )
            })?;
            let turn_id = self.begin_turn();
            self.compaction.just_compacted = false;
            let item_id = format!("{turn_id}:user");
            self.emit(ConversationEvent::MessageDone {
                item_id: item_id.clone(),
                turn_id,
                role: MessageRole::User,
                text: display,
            });
            // The local turn id is not a native receipt.
            return Ok(op.ack(true, None).with_images(op.meta().generation, item_id, positions));
        }
        let readback = self.catalog_supported();
        let (request, expected_model) = self.setting_request(op)?;
        if matches!(op.action(), CheckedAction::ClaudeSetModel { .. }) { self.images = Images::Off; }
        self.grant_revision += 1;
        let revision = self.grant_revision;
        let previous = self.menu.take();
        self.outcome = None;
        let id = request_id();
        // Only failure to enqueue this frame proves that it was never sent.
        let receipt = self.process.as_mut().ok_or_else(unsupported)?.queue_write(
            &ClaudeOutbound::ControlRequest {
                request_id: id.clone(),
                request,
            },
        )?;
        let unknown = || {
            adapter_error(
                "delivery_unknown",
                "Claude model control was not confirmed",
                false,
            )
        };
        ClaudeProcess::wait_for_write(receipt).map_err(|_| {
            self.settings_only = false;
            unknown()
        })?;
        let (response, _) = self
            .wait_for_control_response(&id, self.control_timeout, None)
            .map_err(|_| unknown())?;
        if self.grant_revision != revision {
            self.settings_only = false;
            return Err(unknown());
        }
        match response["subtype"].as_str() {
            Some(kind @ ("success" | "error")) => {
                let accepted = kind == "success";
                if readback {
                    // A definitive refusal preserves the previous verified values.
                    // Rotate both sources so the rejected operation cannot be replayed.
                    if !accepted && let Some(mut menu) = previous {
                        menu.model.source = format!("claude:settings:{id}");
                        if let Some(effort) = &mut menu.effort {
                            effort.source = format!("claude:effort:{id}");
                        }
                        self.menu = Some(menu);
                    }
                    self.record_setting(op, &expected_model, accepted);
                    if self.checked_result(op) == crate::protocol::OperationOutcome::Unknown {
                        self.settings_only = false;
                    }
                }
                Ok(op.ack(accepted, Some(id)))
            }
            _ => {
                self.settings_only = false;
                Err(unknown())
            }
        }
    }

    fn set_model(&mut self, model: &str) -> Result<(), AdapterError> {
        self.images = Images::Off;
        self.grant_revision += 1;
        self.menu = None;
        self.outcome = None;
        self.control(json!({"subtype":"set_model","model":model}))
    }

    fn set_permission_mode(&mut self, mode: &str) -> Result<(), AdapterError> {
        self.grant_revision += 1;
        self.menu = None;
        self.outcome = None;
        self.permission = None;
        self.control(json!({"subtype":"set_permission_mode","mode":mode}))
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        self.facts = None;
        if let Some(process) = &mut self.process {
            process.shutdown()?;
            self.process = None;
        }
        self.events = self.permissions.expire_all();
        self.permission = None;
        self.initialization = None;
        self.discovery = None;
        self.model_source = None;
        self.images = Images::Off;
        self.menu = None;
        self.outcome = None;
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
        self.pump_frames(timeout)?;
        self.poll_images();
        self.poll_skills()?;
        if self.idle() && self.menu.as_ref().is_some_and(|m| m.refresh_on_idle) {
            // Coalesce repeated permission updates. A failed query withdraws
            // the menu without losing the queued turn completion.
            let _ = self.query_model();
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
