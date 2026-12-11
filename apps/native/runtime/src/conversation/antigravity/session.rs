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

use super::protocol::{OpenKind, OpenedSession};

pub(super) struct Session {
    meta: EventMeta,
    opening: Option<OpenKind>,
    turn: Option<String>,
    next_turn: u64,
    next_item: u64,
    message: Option<Message>,
    tools: BTreeMap<String, Tool>,
    history: History,
    replay_prefix: Option<usize>,
    pub commands: Vec<CommandDescriptor>,
    pub prompt_pending: bool,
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
            opening: Some(opened.kind),
            turn: None,
            next_turn: 0,
            next_item: 0,
            message: None,
            tools: BTreeMap::new(),
            history,
            replay_prefix: Some(0),
            commands: Vec::new(),
            prompt_pending: false,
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

    pub fn begin_prompt(&mut self, text: String, events: &mut Vec<Event>) {
        self.flush_message(events);
        self.next_turn += 1;
        let turn_id = format!("acp-turn-{}", self.next_turn);
        self.turn = Some(turn_id.clone());
        events.push(Event::TurnStarted { turn_id });
        let mut message = self.new_message(MessageRole::User, None);
        message.text = text;
        self.emit_message(message, events);
    }

    pub fn finish_prompt(
        &mut self,
        result: Result<StopReason, AdapterError>,
        events: &mut Vec<Event>,
    ) {
        self.prompt_pending = false;
        self.flush_message(events);
        let Some(turn_id) = self.turn.take() else {
            return;
        };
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
            Ok(StopReason::EndTurn) => (TurnEndReason::Completed, None),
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

    pub fn update_commands(&mut self, update: &Value) -> bool {
        // ACP's typed decoder treats malformed or unknown command input as absent.
        // Read the original entries so a structured command never becomes clickable.
        let Some(entries) = update["availableCommands"].as_array() else {
            return false;
        };
        let mut names = HashSet::new();
        self.commands = entries
            .iter()
            .filter_map(|command| {
                let name = command["name"].as_str()?;
                let description = command["description"].as_str()?;
                if name.is_empty()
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
        true
    }

    pub fn update(&mut self, update: SessionUpdate, events: &mut Vec<Event>) -> bool {
        let replay = self.opening == Some(OpenKind::Load);
        if matches!(self.opening, Some(OpenKind::New | OpenKind::Resume)) {
            // No historical activity belongs to a newly opened or resumed run.
            return false;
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
            SessionUpdate::UsageUpdate(_) if self.turn.is_none() && !replay => {
                // Antigravity can send a background reply with no prompt response.
                self.flush_message(events);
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
