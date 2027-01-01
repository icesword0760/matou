use std::collections::{BTreeMap, HashSet};

use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, SessionUpdate, StopReason, ToolCall, ToolCallContent,
    ToolCallLocation, ToolCallStatus, ToolCallUpdate, ToolKind,
};
use serde_json::Value;

use crate::conversation::{
    AdapterError, CommandDescriptor, ConversationEvent as Event, EventEnvelope, EventMeta,
    MessageRole, StartSpec, ToolActivityMetadata, ToolStatus, TurnEndReason,
};

use super::{journal, protocol::{OpenKind, OpenedSession}};

// The CLI publishes executor and network failures as assistant chunks followed by
// end_turn. A model can quote the same text. Only its journal distinguishes
// these two cases, so never stream the unconfirmed diagnostic to the UI.
fn executor_warning(chunk: &ContentChunk) -> bool {
    let ContentBlock::Text(c) = &chunk.content else { return false };
    c.text.starts_with("\n⚠ agent executor error:")
        || c.text.trim().strip_prefix('⚠').is_some_and(|s| {
            s.trim_start_matches('\u{fe0f}').trim_start()
                == "There was a network issue connecting to the server, please try again."
        })
}

pub(super) struct Session {
    pub meta: EventMeta,
    pub mode_selectable: bool,
    pub auto_available: bool,
    pub available_modes: Vec<String>,
    pub settings: Option<super::config::Settings>,
    pub source: String,
    pub revoked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub config: Option<super::adapter::ConfigAttempt>,
    opening: Option<OpenKind>,
    turn: Option<String>,
    prompt_started: u64,
    retry_watch: Option<journal::RetryWatch>,
    context_usage: Option<(u64, u64)>,
    next_turn: u64,
    next_item: u64,
    message: Option<Message>,
    tools: BTreeMap<String, Tool>,
    history: History,
    replay_prefix: Option<usize>,
    pub commands: Vec<CommandDescriptor>,
    pub discovery: std::sync::Arc<crate::protocol::Discovery>,
    pub prompt_pending: bool,
    pub(super) usage_query: Option<super::adapter::usage::Query>,
    pub(super) skills: super::adapter::skills::Skills,
    pub(super) compaction: Option<super::adapter::compact::Attempt>,
    deferred_warning: Option<ContentChunk>,
    pub prompt_images: Option<crate::protocol::SentImages>,
}

#[derive(Default)]
pub(super) struct History {
    id: String,
    messages: Vec<Message>,
    message_ids: HashSet<String>,
    tools: HashSet<String>,
}

struct Message {
    native_id: Option<String>,
    item_id: String,
    role: MessageRole,
    text: String,
}

struct Tool {
    name: String,
    kind: ToolKind,
    native_name: Option<String>,
    locations: Vec<String>,
    status: ToolCallStatus,
    input: Value,
    output: Option<Value>,
    background: bool,
}

impl Session {
    pub fn new(spec: &StartSpec, opened: OpenedSession, mut history: History) -> Self {
        if opened.kind == OpenKind::New || history.id != opened.id {
            history = History {
                id: opened.id.clone(),
                ..History::default()
            };
        }
        Self {
            meta: EventMeta {
                provider: spec.provider,
                card_id: spec.card_id.clone(),
                session_id: opened.id,
                generation: spec.generation,
                sequence: 0,
            },
            mode_selectable: opened.mode_selectable,
            auto_available: opened.auto_available,
            available_modes: opened.available_modes,
            settings: opened.settings,
            source: format!("acp:open:{}", uuid::Uuid::new_v4()),
            revoked: opened.revoked,
            config: None,
            opening: Some(opened.kind),
            turn: None,
            prompt_started: 0,
            retry_watch: None,
            context_usage: None,
            next_turn: 0,
            next_item: 0,
            message: None,
            tools: BTreeMap::new(),
            history,
            replay_prefix: Some(0),
            commands: Vec::new(),
            discovery: std::sync::Arc::new(crate::protocol::Discovery::Unsupported),
            prompt_pending: false,
            usage_query: None,
            skills: Default::default(),
            compaction: None,
            deferred_warning: None,
            prompt_images: None,
        }
    }

    pub fn id(&self) -> &str {
        &self.meta.session_id
    }

    pub fn is_opened(&self) -> bool {
        self.opening.is_none()
    }

    pub fn has_active_operations(&self) -> bool {
        self.prompt_pending || self.tools.values().any(|tool| tool.background)
    }

    pub(super) fn can_cancel_prompt(&self, turn: &str) -> bool {
        self.prompt_pending && self.turn.as_deref() == Some(turn)
            && !self.tools.values().any(|tool| tool.background)
    }

    pub fn into_history(self) -> History {
        self.history
    }

    pub fn envelope(&mut self, event: Event) -> EventEnvelope {
        self.meta.sequence += 1;
        EventEnvelope {
            meta: self.meta.clone(),
            event,
        }
    }

    pub fn opened(&mut self, events: &mut Vec<Event>) {
        self.flush_message(events);
        if self.opening.take() == Some(OpenKind::Load) {
            self.tools.clear();
        }
    }

    pub fn begin_prompt(
        &mut self,
        text: String,
        positions: Option<Vec<(String, usize)>>,
        events: &mut Vec<Event>,
    ) {
        if let Some(q) = self.usage_query.as_mut().filter(|q| q.pending()) {
            q.begin(&text);
            return;
        }
        self.flush_message(events);
        self.context_usage = None;
        self.next_turn += 1;
        self.prompt_started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map_or(u64::MAX, |t| t.as_secs());
        let turn_id = format!("acp-turn-{}", self.next_turn);
        self.turn = Some(turn_id.clone());
        events.push(Event::TurnStarted { turn_id });
        let mut message = self.new_message(MessageRole::User, None);
        message.text = text;
        if self.compaction.as_ref().is_some_and(|a| a.pending()) {
            // Preserve the native spelling for reconciliation on session/load.
            // The visible timeline uses a confirmed checkpoint and task.
            self.history.messages.push(message);
            return;
        }
        // ACP does not echo a user ID. Bind only the original block positions
        // to this locally allocated message, never to a matching text string.
        self.prompt_images = positions.map(|positions| crate::protocol::SentImages {
            generation: self.meta.generation,
            message: message.item_id.clone(),
            positions,
        });
        self.emit_message(message, events);
        self.retry_watch = Some(journal::RetryWatch::new());
    }

    pub(super) fn retry_notice(
        &mut self, journal: impl FnOnce(&str) -> Option<std::fs::File>,
    ) -> Option<EventEnvelope> {
        let watch = self.retry_watch.as_mut()?;
        let prompt = self.history.messages.last().filter(|m| m.role == MessageRole::User)?;
        let retry = watch.check(std::time::Instant::now(), || journal(&self.meta.session_id),
            &prompt.text, self.prompt_started);
        if retry == Some(false) { return None; }
        self.retry_watch = None;
        retry?;
        let turn_id = self.turn.clone()?;
        Some(self.envelope(Event::ResponseRetry { turn_id, partial_item_id: None }))
    }

    fn compact_marker(&mut self, marker: super::adapter::compact::Marker, events: &mut Vec<Event>) {
        events.push(Event::CompactionBoundary);
        if let Some(task) = marker.task && let Some(turn) = &self.turn {
            events.push(Event::MessageDone {
                turn_id: turn.clone(), item_id: format!("{turn}-follow-up"),
                role: MessageRole::User, text: task,
            });
        }
    }

    /// ACP confirms delivery of a prompt, not the objective's eventual success.
    /// Retire the activity indicator at the end of this prompt, never mark it complete.
    pub(super) fn active_goal(&mut self, objective: Option<&str>) {
        use crate::protocol::{CommandSource, Discovery, GoalPhase};
        let Discovery::Ready(items) = &*self.discovery else {return};
        let Some(index)=items.iter().position(|i|matches!(&i.source,CommandSource::NativeGoal(v)
            if (v.phase==GoalPhase::Active)!=objective.is_some())) else {return};
        let Discovery::Ready(items)=std::sync::Arc::make_mut(&mut self.discovery) else {return};
        if let CommandSource::NativeGoal(view)=&mut items[index].source {
            view.phase=if objective.is_some(){GoalPhase::Active}else{GoalPhase::None};
            view.objective=objective.unwrap_or_default().into();
        }
    }

    pub fn finish_prompt(
        &mut self,
        result: Result<super::adapter::PromptResult, AdapterError>,
        events: &mut Vec<Event>,
        journal: impl FnOnce(&str) -> Option<std::fs::File>,
    ) {
        self.prompt_pending = false;
        self.active_goal(None);
        self.retry_watch = None;
        if let Some(q) = self.usage_query.as_mut().filter(|q| q.pending()) {
            q.finish(&result);
            return;
        }
        let mut delivered = self.compaction.as_ref().is_none_or(|a| !a.pending());
        if let Some(marker) = self.compaction.as_mut().and_then(|a| a.finish(&result)) {
            delivered = marker.task.is_some();
            self.compact_marker(marker, events);
        }
        let mut rejected = false;
        if let Some(warning) = self.deferred_warning.take() {
            if executor_warning(&warning) && let ContentBlock::Text(c) = &warning.content {
                let prompt = self.history.messages.iter().rev()
                    .find(|m| m.role == MessageRole::User).map_or("", |m| m.text.as_str());
                rejected = !journal(self.id()).is_some_and(|file| {
                    journal::confirms_reply(file,
                        warning.message_id.as_ref().map(|id| id.0.as_ref()),
                        &c.text, prompt, self.prompt_started)
                });
            }
            if delivered && !rejected {
                self.append(warning, MessageRole::Assistant, events);
            }
        }
        self.flush_message(events);
        let Some(turn_id) = self.turn.take() else {
            return;
        };
        let context = self.context_usage.take();
        let result = result.map(|response| {
            if let Some((input_tokens, output_tokens)) = response.usage {
                events.push(Event::UsageUpdated {
                    input_tokens,
                    output_tokens,
                });
            } else if let Some((used, size)) = context {
                events.push(Event::ContextUsageUpdated { used, size });
            }
            response.reason
        });
        if matches!(result, Ok(StopReason::Cancelled)) {
            for (tool_id, tool) in self.tools.extract_if(.., |_, tool| !tool.background) {
                self.history.tools.insert(tool_id.clone());
                events.push(Event::ToolEnded {
                    tool_id,
                    status: ToolStatus::Cancelled,
                    output: tool.output,
                });
            }
        } else {
            for (id, tool) in &mut self.tools {
                if tool.status == ToolCallStatus::InProgress
                    && (tool.kind == ToolKind::Execute
                        || matches!(tool.name.as_str(), "Run schedule" | "Running schedule"))
                    && !tool.background
                {
                    tool.background = true;
                    events.push(Event::BackgroundTaskStarted {
                        task_id: id.clone(),
                        parent_turn_id: turn_id.clone(),
                    });
                }
            }
        }
        let (reason, detail) = match result {
            Ok(StopReason::EndTurn) if !rejected => (TurnEndReason::Completed, None),
            Ok(StopReason::Cancelled) => (TurnEndReason::Interrupted, None),
            Ok(_) => (TurnEndReason::Failed, None),
            Err(error) => {
                events.push(Event::Error {
                    code: error.code,
                    message: error.message.clone(),
                    retryable: error.retryable,
                });
                (TurnEndReason::Failed, Some(error.message))
            }
        };
        events.push(Event::TurnEnded {
            turn_id,
            reason,
            detail,
        });
    }

    pub fn update_commands(&mut self, update: &Value, builtins: Option<(super::adapter::ServerBuild, u64)>) -> bool {
        // ACP's typed decoder treats malformed or unknown command input as absent.
        // Read the original entries so a structured command never becomes clickable.
        let Some(entries) = update["availableCommands"].as_array() else {
            self.commands.clear();
            self.discovery = std::sync::Arc::new(crate::protocol::Discovery::Unsupported);
            return false;
        };
        let mut names = HashSet::new();
        self.commands = entries
            .iter()
            .filter_map(|command| {
                let name = command["name"].as_str()?;
                let description = command["description"].as_str()?;
                if command.get("hidden").is_some_and(|v| v != false)
                    || command.get("userInvocable").is_some_and(|v| v != true)
                    || command.get("enabled").is_some_and(|v| v != true)
                    || name.is_empty()
                    || name
                        .chars()
                        .any(|c| c == '/' || c.is_whitespace() || c.is_control())
                    || !match &command["input"] {
                        Value::Null => true,
                        Value::Object(input) => {
                            input.get("hint").is_some_and(Value::is_string)
                                && input
                                    .keys()
                                    .all(|key| matches!(key.as_str(), "hint" | "_meta"))
                        }
                        _ => false,
                    }
                    || !names.insert(name)
                {
                    return None;
                }
                Some(CommandDescriptor {
                    name: name.into(),
                    description: description.into(),
                })
            })
            .collect();
        self.discovery = super::super::composer::catalog::announced(self.commands.iter().map(|cmd| {
            let source = builtins.map_or(crate::protocol::CommandSource::Session,
                |(b, revision)| b.source(&cmd.name, entries, revision));
            (cmd.name.as_str(), source)
        }));
        true
    }

    pub fn update(&mut self, update: SessionUpdate, events: &mut Vec<Event>) -> bool {
        if let Some(q) = self.usage_query.as_mut().filter(|q| q.pending())
            && let SessionUpdate::AgentMessageChunk(chunk) = &update
            && chunk.message_id.is_none()
        {
            q.chunk(&chunk.content);
            return true;
        }
        let replay = self.opening == Some(OpenKind::Load);
        if matches!(update, SessionUpdate::AgentMessageChunk(_) | SessionUpdate::ToolCall(_)) {
            self.retry_watch = None;
        }
        if matches!(self.opening, Some(OpenKind::New | OpenKind::Resume)) {
            // No historical activity belongs to a newly opened or resumed run.
            return false;
        }
        if !replay && self.turn.is_some() && let SessionUpdate::AgentMessageChunk(ref chunk) = update
            && let ContentBlock::Text(content) = &chunk.content
        {
            if let Some(held) = &mut self.deferred_warning
                && held.message_id == chunk.message_id
                && let ContentBlock::Text(previous) = &mut held.content
            {
                previous.text.push_str(&content.text);
                return true;
            }
            if executor_warning(chunk) || (self.deferred_warning.is_none()
                && self.compaction.as_ref().is_some_and(|a| a.awaiting_first_chunk())
                && content.text.trim_start().starts_with('⚠'))
            {
                self.deferred_warning = Some(chunk.clone());
                return true;
            }
        }
        if !replay && matches!(update, SessionUpdate::AgentMessageChunk(_) | SessionUpdate::ToolCall(_))
            && !self.deferred_warning.as_ref().is_some_and(executor_warning)
            && let Some(marker) = self.compaction.as_mut().and_then(|a| a.before_answer())
        {
            self.compact_marker(marker, events);
            if let Some(warning) = self.deferred_warning.take() {
                self.append(warning, MessageRole::Assistant, events);
            }
        }
        match update {
            SessionUpdate::UserMessageChunk(chunk) if replay => {
                self.append(chunk, MessageRole::User, events)
            }
            SessionUpdate::UserMessageChunk(_) if self.turn.is_some() => true,
            SessionUpdate::AgentMessageChunk(chunk) => {
                self.append(chunk, MessageRole::Assistant, events)
            }
            SessionUpdate::ToolCall(call) => self.add_tool(call, replay, events),
            SessionUpdate::ToolCallUpdate(update) => self.update_tool(update, replay, events),
            SessionUpdate::UsageUpdate(update) => {
                if !replay && self.turn.is_none() {
                    // Background replies can end without a prompt response.
                    self.flush_message(events);
                } else if !replay && update.used > 0 && update.used <= update.size {
                    self.context_usage = Some((update.used, update.size));
                }
                true
            }
            _ => false,
        }
    }

    fn append(&mut self, chunk: ContentChunk, role: MessageRole, events: &mut Vec<Event>) -> bool {
        let ContentBlock::Text(content) = chunk.content else {
            return false;
        };
        let native_id = chunk.message_id.map(|id| id.0.to_string());
        if self.opening.is_none()
            && native_id
                .as_ref()
                .is_some_and(|id| self.history.message_ids.contains(id))
        {
            return true;
        }
        if self
            .message
            .as_ref()
            .is_some_and(|message| message.role != role || message.native_id != native_id)
        {
            self.flush_message(events);
        }
        if self.message.is_none() {
            self.message = Some(self.new_message(role, native_id));
        }
        if let Some(message) = self.message.as_mut() {
            message.text.push_str(&content.text);
            if self.opening.is_none() && role == MessageRole::Assistant {
                events.push(Event::MessageDelta {
                    turn_id: self.turn.clone().unwrap_or_else(|| message.item_id.clone()),
                    item_id: message.item_id.clone(),
                    text: content.text,
                });
            }
        }
        true
    }

    fn new_message(&mut self, role: MessageRole, native_id: Option<String>) -> Message {
        self.next_item += 1;
        let item_id = native_id.as_ref().map_or_else(
            || format!("acp-message-{}", self.next_item),
            |id| format!("acp-native-message:{role:?}:{id}"),
        );
        Message {
            native_id,
            item_id,
            role,
            text: String::new(),
        }
    }

    fn flush_message(&mut self, events: &mut Vec<Event>) {
        if let Some(message) = self.message.take() {
            self.emit_message(message, events);
        }
    }

    fn emit_message(&mut self, message: Message, events: &mut Vec<Event>) {
        if self.opening == Some(OpenKind::Load) {
            if let Some(index) = self.replay_prefix
                && let Some(old) = self.history.messages.get_mut(index)
                && old.role == message.role
                && match (&old.native_id, &message.native_id) {
                    (Some(old_id), Some(id)) => old_id == id,
                    _ => old.text == message.text,
                }
            {
                self.replay_prefix = Some(index + 1);
                if let Some(id) = message.native_id {
                    self.history.message_ids.insert(id.clone());
                    // A live user message has no provider ID until the first
                    // replay. Keep its ID so normalized text still aligns later.
                    if old.native_id.is_none() {
                        old.native_id = Some(id);
                    }
                }
                return;
            }
            if message
                .native_id
                .as_ref()
                .is_some_and(|id| self.history.message_ids.contains(id))
            {
                return;
            }
            self.replay_prefix = None;
        }
        if let Some(id) = &message.native_id {
            self.history.message_ids.insert(id.clone());
        }
        events.push(Event::MessageDone {
            turn_id: self.turn.clone().unwrap_or_else(|| message.item_id.clone()),
            item_id: message.item_id.clone(),
            role: message.role,
            text: message.text.clone(),
        });
        self.history.messages.push(message);
    }

    fn add_tool(&mut self, call: ToolCall, replay: bool, events: &mut Vec<Event>) -> bool {
        let id = call.tool_call_id.0.to_string();
        if self
            .message
            .as_ref()
            .is_some_and(|message| message.native_id.is_none())
        {
            self.flush_message(events);
        }
        if self.history.tools.contains(&id) || self.tools.contains_key(&id) {
            return true;
        }
        let tool = Tool {
            name: call.title,
            kind: call.kind,
            native_name: call.name,
            locations: location_paths(call.locations),
            status: call.status,
            input: call.raw_input.unwrap_or(Value::Null),
            output: call.raw_output.or_else(|| tool_content(&call.content)),
            background: false,
        };
        if !replay {
            events.push(tool.started(&id, false));
        }
        self.tools.insert(id.clone(), tool);
        self.finish_tool(&id, replay, events);
        true
    }

    fn update_tool(
        &mut self,
        update: ToolCallUpdate,
        replay: bool,
        events: &mut Vec<Event>,
    ) -> bool {
        let id = update.tool_call_id.0.as_ref();
        if self.history.tools.contains(id) {
            return true;
        }
        let Some(tool) = self.tools.get_mut(id) else {
            return false;
        };
        let fields = update.fields;
        let previous_status = tool.status;
        let metadata_changed =
            fields.kind.is_some() || fields.name.is_some() || fields.locations.is_some();
        if let Some(status) = fields.status {
            tool.status = status;
        }
        if let Some(kind) = fields.kind {
            tool.kind = kind;
        }
        if let Some(title) = &fields.title {
            tool.name.clone_from(title);
        }
        if let Some(name) = fields.name {
            tool.native_name = Some(name);
        }
        if let Some(locations) = fields.locations {
            tool.locations = location_paths(locations);
        }
        if let Some(input) = &fields.raw_input {
            tool.input.clone_from(input);
        }
        let activity_changed = metadata_changed
            || (previous_status == ToolCallStatus::Pending
                && tool.status == ToolCallStatus::InProgress);
        if !replay && (activity_changed || fields.title.is_some() || fields.raw_input.is_some()) {
            events.push(Event::ToolUpdated {
                tool_id: id.into(),
                name: fields.title,
                input: fields.raw_input,
                activity: activity_changed.then(|| tool.activity(false)),
            });
        }
        if let Some(output) = fields
            .raw_output
            .or_else(|| fields.content.as_deref().and_then(tool_content))
        {
            tool.output = Some(output);
        }
        self.finish_tool(id, replay, events);
        true
    }

    fn finish_tool(&mut self, id: &str, replay: bool, events: &mut Vec<Event>) {
        let status = match self.tools.get(id).map(|tool| tool.status) {
            Some(ToolCallStatus::Completed) => ToolStatus::Succeeded,
            Some(ToolCallStatus::Failed) => ToolStatus::Failed,
            _ => return,
        };
        let Some(tool) = self.tools.remove(id) else {
            return;
        };
        if replay {
            events.push(tool.started(id, true));
        }
        events.push(Event::ToolEnded {
            tool_id: id.into(),
            status,
            output: tool.output,
        });
        if tool.background {
            events.push(Event::BackgroundTaskEnded {
                task_id: id.into(),
                status,
            });
        }
        self.history.tools.insert(id.to_owned());
    }
}

impl Tool {
    fn activity(&self, replay: bool) -> ToolActivityMetadata {
        ToolActivityMetadata {
            kind: serde_json::to_value(self.kind)
                .ok()
                .and_then(|kind| kind.as_str().map(str::to_owned)),
            name: self.native_name.clone(),
            locations: self.locations.clone(),
            replay,
            pending: self.status == ToolCallStatus::Pending,
            elapsed_seconds: None,
        }
    }

    fn started(&self, id: &str, replay: bool) -> Event {
        Event::ToolStarted {
            activity: Some(self.activity(replay)),
            tool_id: id.into(),
            item_id: id.into(),
            name: self.name.clone(),
            input: self.input.clone(),
        }
    }
}

fn location_paths(locations: Vec<ToolCallLocation>) -> Vec<String> {
    locations
        .into_iter()
        .map(|location| location.path.to_string_lossy().into_owned())
        .collect()
}

fn tool_content(content: &[ToolCallContent]) -> Option<Value> {
    if content.is_empty() {
        return None;
    }
    serde_json::to_value(content).ok()
}
