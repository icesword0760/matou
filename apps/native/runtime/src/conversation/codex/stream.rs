use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use super::super::AdapterError;
use super::super::{ConversationEvent as Event, MessageRole, ToolStatus, TurnEndReason};
use super::process::failure;
use crate::protocol::OperationOutcome;

#[derive(Default)]
pub(super) struct Stream {
    pub(super) root: Option<String>,
    pub(super) turns_started: u64,
    pub(super) completed_turns: HashSet<String>,
    pub(super) completed_items: HashSet<String>,
    started_tools: HashMap<String, Value>,
    pending_directive_deltas: HashMap<String, String>,
    streamed_messages: HashSet<String>,
    historical_turns: HashSet<String>,
    terminals: BTreeMap<String, Terminal>,
    background_agents: HashSet<String>,
    compact: Option<CompactRequest>,
    pub(super) has_compactable_history: bool,
    compact_item: Option<String>,
    compact_completed: bool,
    boundary_shown: bool,
    usage: Option<(u64, u64)>,
    review: Option<Review>,
}

// thread/compact/start replies with {}. In a single-writer connection the
// only attributable receipt is a fresh turn containing just the matching
// contextCompaction start/end pair, followed by a successful turn end.
// A normal turn can also contain an automatic compaction.
struct CompactRequest {
    op: String,
    turn: Option<String>,
    result: Option<OperationOutcome>,
}

// An inline review has one public turn (items and completion) and one
// execution turn (turn/started, thread/read and turn/interrupt). Never adopt
// an arbitrary active turn from a later read as the interrupt target.
#[derive(Default)]
struct Review {
    entered: bool,
    execution: Option<String>,
    conflict: bool,
    answer: Option<Event>,
}

struct Terminal {
    process_id: String,
    turn_id: String,
    detached: bool,
}

impl Stream {
    pub(super) fn await_compaction(&mut self, op: &str, before: u64) {
        self.compact = Some(CompactRequest {
            op: op.to_owned(),
            turn: None,
            // A turn already running before RPC acceptance is ambiguous.
            result: (self.turns_started != before).then_some(OperationOutcome::Accepted),
        });
    }

    pub(super) fn compact_result(&self, op: &str) -> Option<OperationOutcome> {
        match &self.compact {
            Some(request) if request.op == op => request.result,
            _ => Some(OperationOutcome::Unknown),
        }
    }

    fn pending_compact(&mut self) -> Option<&mut CompactRequest> {
        self.compact.as_mut().filter(|r| r.result.is_none())
    }

    fn mark_compaction(&mut self, events: &mut Vec<Event>) {
        if !self.boundary_shown {
            self.boundary_shown = true;
            events.push(Event::CompactionBoundary);
        }
    }

    fn finish_compaction(&mut self, id: &str, turn: &Value, events: &mut Vec<Event>) {
        let compacted = self.compact_completed
            && turn["status"] == "completed" && turn["error"].is_null();
        if compacted {
            self.mark_compaction(events);
        }
        let Some(request) = self.compact.as_mut().filter(|r| r.result.is_none()) else { return };
        // Some clients include the final items, others only stream them.
        let compact_only = turn["items"].as_array().is_some_and(|items| {
            items.is_empty() || (items.len() == 1
                && items[0]["type"] == "contextCompaction"
                && items[0]["id"].as_str() == self.compact_item.as_deref())
        });
        if compacted && compact_only && request.turn.as_deref() == Some(id) {
            self.has_compactable_history = false;
            request.result = Some(OperationOutcome::Applied);
        } else if request.turn.as_deref() == Some(id) && compact_only
            && self.compact_item.is_some() && !self.boundary_shown && turn["status"] == "interrupted"
        {
            request.result = Some(OperationOutcome::CompactionInterrupted);
        } else {
            request.result = Some(OperationOutcome::Accepted);
        }
    }

    pub(super) fn restore(&mut self, history: &Value) -> Option<Event> {
        let turns = history.as_array()?;
        let mut active = None;
        for turn in turns {
            let Some(id) = turn["id"].as_str() else {
                continue;
            };
            match turn["status"].as_str() {
                Some("inProgress") => active = Some(id),
                Some("completed" | "interrupted" | "failed") => {
                    self.historical_turns.insert(id.into());
                    self.completed_turns.insert(id.into());
                    for item in turn["items"].as_array().into_iter().flatten() {
                        if item["type"] == "contextCompaction" && turn["status"] == "completed" {
                            self.has_compactable_history = false;
                        } else if is_context_item(item) {
                            self.has_compactable_history = true;
                        }
                    }
                }
                _ => {}
            }
        }
        active.and_then(|id| self.begin(id))
    }

    pub(super) fn begin(&mut self, id: &str) -> Option<Event> {
        if self.root.is_some() || self.completed_turns.contains(id) {
            return None;
        }
        self.root = Some(id.into());
        self.turns_started += 1;
        self.compact_item = None;
        self.compact_completed = false;
        self.boundary_shown = false;
        Some(Event::TurnStarted { turn_id: id.into() })
    }

    pub(super) fn begin_review(&mut self, id: &str) -> Option<Event> {
        let event = self.begin(id)?;
        self.review = Some(Review::default());
        Some(event)
    }

    pub(super) fn reviewing(&self) -> bool {
        self.review.is_some()
    }

    pub(super) fn review_execution(&self, turn: &str, thread: &Value) -> Option<String> {
        let review = self.review.as_ref()?;
        let execution = review.execution.as_deref()?;
        let mut running = thread["turns"].as_array()?.iter().filter(|t| t["status"] == "inProgress");
        (self.root.as_deref() == Some(turn) && !review.conflict
            && running.next()?["id"] == execution && running.next().is_none()
            && !self.completed_turns.contains(execution))
            .then(|| execution.to_owned())
    }

    pub(super) fn notification(
        &mut self,
        thread: &str,
        method: &str,
        params: &Value,
    ) -> Result<Option<Vec<Event>>, AdapterError> {
        if params["threadId"].as_str() != Some(thread) {
            return Ok(None);
        }
        let turn = params["turnId"]
            .as_str()
            .or_else(|| params["turn"]["id"].as_str());
        if turn.is_some_and(|id| self.historical_turns.contains(id)) {
            return Ok(Some(Vec::new()));
        }
        let mut events = Vec::new();
        match method {
            "thread/tokenUsage/updated" => {
                // total is a thread snapshot. Cache and reasoning are already included.
                if let Some(id) = params["turnId"].as_str()
                    && !id.is_empty()
                    && self.root.as_deref() == Some(id)
                    && let Some((input_tokens, output_tokens)) =
                        super::super::events::token_counts(&params["tokenUsage"]["total"])
                    && self.usage.is_none_or(|(input, output)| {
                        input_tokens >= input
                            && output_tokens >= output
                            && (input_tokens, output_tokens) != (input, output)
                    })
                {
                    self.usage = Some((input_tokens, output_tokens));
                    events.push(Event::UsageUpdated {
                        input_tokens,
                        output_tokens,
                    });
                }
            }
            "turn/started" => {
                let id = field(&params["turn"], "id")?;
                let fresh = self.root.is_none() && !self.completed_turns.contains(id);
                if let Some(request) = self.pending_compact() {
                    if fresh && !id.is_empty() && params["turn"]["status"] == "inProgress"
                        && params["turn"]["items"].as_array().is_some_and(Vec::is_empty)
                    {
                        request.turn = Some(id.to_owned());
                    } else {
                        request.result = Some(OperationOutcome::Accepted);
                    }
                }
                if let Some(review) = &mut self.review {
                    if review.entered && !self.completed_turns.contains(id) {
                        let first = review.execution.get_or_insert_with(|| id.to_owned());
                        review.conflict |= first != id;
                    }
                } else {
                    events.extend(self.begin(id));
                }
            }
            "turn/completed" => {
                let turn = &params["turn"];
                let id = field(turn, "id")?;
                let reason = match field(turn, "status")? {
                    "completed" => TurnEndReason::Completed,
                    "interrupted" => TurnEndReason::Interrupted,
                    "failed" => TurnEndReason::Failed,
                    _ => return Ok(None),
                };
                if self.completed_turns.insert(id.into()) {
                    if self.root.as_deref() == Some(id) {
                        self.finish_compaction(id, turn, &mut events);
                        self.root = None;
                        // On interrupt Codex also sends an exitedReviewMode item
                        // and a synthetic assistant reply. Neither is a finding.
                        if let Some(review) = self.review.take()
                            && reason == TurnEndReason::Completed
                        {
                            events.extend(review.answer);
                        }
                    }
                    for terminal in self
                        .terminals
                        .values_mut()
                        .filter(|terminal| terminal.turn_id == id && !terminal.detached)
                    {
                        terminal.detached = true;
                        events.push(Event::BackgroundTaskStarted {
                            task_id: format!("terminal:{}", terminal.process_id),
                            parent_turn_id: id.into(),
                        });
                    }
                    events.push(Event::TurnEnded {
                        detail: turn["error"]["message"].as_str().map(str::to_owned),
                        turn_id: id.into(),
                        reason,
                    });
                }
            }
            "item/agentMessage/delta" | "item/plan/delta" => {
                if self.review.is_some() && turn == self.root.as_deref() {
                    return Ok(Some(events));
                }
                let item_id = field(params, "itemId")?;
                if !self.completed_items.contains(item_id) {
                    let delta = field(params, "delta")?;
                    if method == "item/agentMessage/delta"
                        && !self.streamed_messages.contains(item_id)
                    {
                        let buffered = self
                            .pending_directive_deltas
                            .entry(item_id.to_owned())
                            .or_default();
                        buffered.push_str(delta);
                        if super::could_be_browser_complete_directive_prefix(buffered) {
                            return Ok(Some(events));
                        }
                        let text = self
                            .pending_directive_deltas
                            .remove(item_id)
                            .unwrap_or_default();
                        self.streamed_messages.insert(item_id.to_owned());
                        events.push(Event::MessageDelta {
                            turn_id: field(params, "turnId")?.into(),
                            item_id: item_id.into(),
                            text,
                        });
                    } else {
                        events.push(Event::MessageDelta {
                            turn_id: field(params, "turnId")?.into(),
                            item_id: item_id.into(),
                            text: delta.into(),
                        });
                    }
                }
            }
            "item/commandExecution/outputDelta"
            | "item/fileChange/outputDelta"
            | "item/reasoning/summaryTextDelta"
            | "item/reasoning/textDelta" => {
                let tool_id = field(params, "itemId")?;
                if self.started_tools.contains_key(tool_id)
                    && !self.completed_items.contains(tool_id)
                {
                    events.push(Event::ToolOutput {
                        tool_id: tool_id.into(),
                        chunk: field(params, "delta")?.into(),
                    });
                }
            }
            "item/started" | "item/completed" => {
                let completed = method == "item/completed";
                let turn = field(params, "turnId")?;
                if !self.item(turn, &params["item"], completed, &mut events)? {
                    return Ok(None);
                }
            }
            "thread/compacted" => {
                // Legacy boundary notifications have no item receipt.
                if self.root.as_deref() == Some(field(params, "turnId")?) {
                    self.mark_compaction(&mut events);
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(events))
    }

    fn item(
        &mut self,
        turn: &str,
        item: &Value,
        completed: bool,
        events: &mut Vec<Event>,
    ) -> Result<bool, AdapterError> {
        let id = field(item, "id")?;
        let kind = field(item, "type")?;
        if self.completed_items.contains(id) {
            return Ok(true);
        }
        if self.root.as_deref() == Some(turn) {
            if completed && is_context_item(item) {
                self.has_compactable_history = true;
            }
            if kind == "contextCompaction" && !id.is_empty() && !completed && self.compact_item.is_none() {
                self.compact_item = Some(id.to_owned());
            } else if kind == "contextCompaction" && completed && self.compact_item.as_deref() == Some(id) {
                self.compact_completed = true;
            } else if let Some(request) = self.pending_compact() {
                request.result = Some(OperationOutcome::Accepted);
            }
        }
        match kind {
            "enteredReviewMode" => {
                events.extend(self.begin_review(turn));
                if self.root.as_deref() == Some(turn) && let Some(review) = &mut self.review {
                    review.entered = true;
                }
            }
            "exitedReviewMode" | "agentMessage"
                if self.root.as_deref() == Some(turn) && self.review.is_some() => {
                let key = if kind == "agentMessage" { "text" } else { "review" };
                if completed && let Some(review) = &mut self.review
                    && let Some(text) = item[key].as_str().filter(|s| !s.trim().is_empty())
                {
                    review.answer = Some(Event::MessageDone {
                        turn_id: turn.into(), item_id: id.into(),
                        role: MessageRole::Assistant, text: text.into(),
                    });
                }
            }
            "agentMessage" if completed && let Some(event) = super::async_questions::event(item) => {
                events.push(event);
            }
            "userMessage" | "agentMessage" | "plan" => {
                if completed {
                    let buffered = self.pending_directive_deltas.remove(id);
                    self.streamed_messages.remove(id);
                    if kind == "agentMessage" {
                        let raw_text = item["text"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .or(buffered.as_deref());
                        if raw_text.is_some_and(super::is_browser_complete_directive) {
                            self.completed_items.insert(id.into());
                            return Ok(true);
                        }
                        let phase = match item["phase"].as_str() {
                            Some("commentary") => Some(crate::conversation::AssistantMessagePhase::Commentary),
                            Some("partial_answer") => Some(crate::conversation::AssistantMessagePhase::PartialAnswer),
                            Some("final_answer") => Some(crate::conversation::AssistantMessagePhase::FinalAnswer),
                            _ => None,
                        };
                        let async_delivery = item["delivery"] == "async";
                        if phase.is_some() || async_delivery {
                            events.push(Event::MessagePhaseRecorded {
                                turn_id: turn.into(),
                                item_id: id.into(),
                                phase,
                                async_delivery,
                            });
                        }
                    }
                    let (role, text) = if kind != "userMessage" {
                        (MessageRole::Assistant, field(item, "text")?.to_owned())
                    } else {
                        let parts = item["content"].as_array().map(Vec::as_slice).unwrap_or_default();
                        let inline = parts.iter().any(super::is_image);
                        let text = parts.iter()
                            .filter_map(|part| match part["type"].as_str()? {
                                "text" => part["text"].as_str(),
                                _ if super::is_image(part) => Some("[图片]"),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join(if inline { "" } else { "\n" });
                        (MessageRole::User, text)
                    };
                    events.push(Event::MessageDone {
                        turn_id: turn.into(),
                        item_id: id.into(),
                        role,
                        text,
                    });
                }
            }
            "subAgentActivity" => {
                if completed {
                    let child = field(item, "agentThreadId")?;
                    match field(item, "kind")? {
                        "started" => self.agent(child, turn, None, events),
                        "completed" => self.agent(child, turn, Some(ToolStatus::Succeeded), events),
                        "interrupted" => {
                            self.agent(child, turn, Some(ToolStatus::Cancelled), events)
                        }
                        _ => {}
                    }
                }
            }
            "commandExecution"
            | "fileChange"
            | "mcpToolCall"
            | "dynamicToolCall"
            | "reasoning"
            | "webSearch"
            | "imageView"
            | "collabAgentToolCall" => {
                if !self.started_tools.contains_key(id) && self.completed_turns.contains(turn) {
                    // A delayed item without a known start must not become a
                    // new tool in the next live turn.
                    return Ok(true);
                }
                let name = item["tool"].as_str().unwrap_or(kind);
                let activity = activity_input(kind, item);
                if let Some(previous) = self.started_tools.get_mut(id) {
                    if let (Value::Object(previous), Value::Object(fields)) = (previous, activity)
                        && fields
                            .iter()
                            .any(|(key, value)| previous.get(key) != Some(value))
                    {
                        previous.extend(fields);
                        events.push(Event::ToolUpdated {
                            tool_id: id.into(),
                            name: None,
                            input: Some(Value::Object(previous.clone())),
                            activity: None,
                        });
                    }
                } else {
                    self.started_tools.insert(id.into(), activity);
                    events.push(Event::ToolStarted {
                        activity: None,
                        tool_id: id.into(),
                        item_id: id.into(),
                        name: name.into(),
                        input: item.clone(),
                    });
                }
                if completed {
                    self.started_tools.remove(id);
                    events.push(Event::ToolEnded {
                        tool_id: id.into(),
                        status: tool_status(item),
                        output: Some(item.clone()),
                    });
                }
                if kind == "commandExecution" {
                    if completed {
                        if let Some(terminal) = self.terminals.remove(id)
                            && terminal.detached
                        {
                            events.push(Event::BackgroundTaskEnded {
                                task_id: format!("terminal:{}", terminal.process_id),
                                status: tool_status(item),
                            });
                        }
                    } else if item["status"] == "inProgress"
                        && let Some(process_id) = item["processId"].as_str()
                    {
                        let terminal = Terminal {
                            process_id: process_id.into(),
                            turn_id: turn.into(),
                            detached: false,
                        };
                        self.terminals.entry(id.into()).or_insert(terminal);
                    }
                }
                if kind == "collabAgentToolCall"
                    && let Some(states) = item["agentsStates"].as_object()
                {
                    for (child, state) in states {
                        match state["status"].as_str() {
                            Some("pendingInit" | "running") => {
                                self.agent(child, turn, None, events)
                            }
                            Some("completed") => {
                                self.agent(child, turn, Some(ToolStatus::Succeeded), events)
                            }
                            Some("errored" | "notFound") => {
                                self.agent(child, turn, Some(ToolStatus::Failed), events)
                            }
                            Some("interrupted" | "shutdown") => {
                                self.agent(child, turn, Some(ToolStatus::Cancelled), events)
                            }
                            _ => {}
                        }
                    }
                }
            }
            "contextCompaction" => {}
            _ => return Ok(false),
        }
        if completed {
            self.completed_items.insert(id.into());
        }
        Ok(true)
    }

    fn agent(
        &mut self,
        child: &str,
        turn: &str,
        terminal: Option<ToolStatus>,
        events: &mut Vec<Event>,
    ) {
        let task_id = format!("agent:{child}");
        if let Some(status) = terminal {
            if self.background_agents.remove(child) {
                events.push(Event::BackgroundTaskEnded { task_id, status });
            }
        } else if self.background_agents.insert(child.into()) {
            events.push(Event::BackgroundTaskStarted {
                task_id,
                parent_turn_id: turn.into(),
            });
        }
    }
}

fn is_context_item(item: &Value) -> bool {
    matches!(item["type"].as_str(), Some("userMessage" | "agentMessage" | "plan"
        | "commandExecution" | "fileChange" | "mcpToolCall" | "dynamicToolCall" | "exitedReviewMode"))
}

fn activity_input(kind: &str, item: &Value) -> Value {
    let keys: &[&str] = match kind {
        "commandExecution" => &["command", "commandActions"],
        "fileChange" => &["changes"],
        "webSearch" => &["query", "action"],
        "imageView" => &["path"],
        _ => &[],
    };
    Value::Object(
        keys.iter()
            .filter_map(|&key| {
                let value = item.get(key).filter(|value| !value.is_null())?;
                let value = if key == "changes" {
                    // Patch contents already belong to the full tool result. Keep
                    // only the paths and change kinds in the activity update.
                    Value::Array(value.as_array()?.iter().map(|change| {
                serde_json::json!({"path": change["path"], "kind": change["kind"]})
            }).collect())
                } else {
                    value.clone()
                };
                Some((key.to_owned(), value))
            })
            .collect(),
    )
}

pub(super) fn field<'a>(params: &'a Value, key: &str) -> Result<&'a str, AdapterError> {
    params[key]
        .as_str()
        .ok_or_else(|| failure("invalid_frame", format!("Codex omitted {key}"), false))
}

fn tool_status(item: &Value) -> ToolStatus {
    match item["status"].as_str() {
        Some("failed") => ToolStatus::Failed,
        Some("declined" | "interrupted") => ToolStatus::Cancelled,
        _ if item["exitCode"].as_i64().is_some_and(|code| code != 0) => ToolStatus::Failed,
        _ => ToolStatus::Succeeded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn user_image_markers_keep_byte_offsets_without_paths_or_urls() {
        let mut stream = Stream::default();
        stream.begin("a");
        let frame = json!({"threadId":"t","turnId":"a","item":{"id":"i","type":"userMessage","content":[
            {"type":"text","text":"甲[图片]"},{"type":"image","url":"data:image/png;base64,AA=="},
            {"type":"text","text":"乙"},{"type":"localImage","path":"private"}
        ]}});
        let events = stream.notification("t","item/completed",&frame).unwrap().unwrap();
        assert!(matches!(events.as_slice(),
            [Event::MessageDone { role: MessageRole::User, text, .. }] if text == "甲[图片][图片]乙[图片]"));
    }

    #[test]
    fn native_plan_replaces_its_streamed_text_and_is_not_a_tool() {
        let mut stream = Stream::default();
        stream.notification("t", "turn/started", &json!({
            "threadId":"t", "turn":{"id":"a","status":"inProgress"}
        })).unwrap();
        let item = json!({"threadId":"t","turnId":"a","item":{"id":"p","type":"plan","text":"1. One\n2. Two"}});
        let delta = json!({"threadId":"t","turnId":"a","itemId":"p","delta":"1."});
        let mut frame = |name: &str, params: &Value| stream.notification("t", name, params).unwrap().unwrap();
        assert!(frame("item/started", &item).is_empty());
        assert!(matches!(frame("item/plan/delta", &delta).as_slice(),
            [Event::MessageDelta { item_id, text, .. }] if item_id == "p" && text == "1."));
        assert!(matches!(frame("item/completed", &item).as_slice(),
            [Event::MessageDone { item_id, role: MessageRole::Assistant, text, .. }]
            if item_id == "p" && text == "1. One\n2. Two"));
        assert!(frame("item/plan/delta", &delta).is_empty());
    }

    #[test]
    fn browser_complete_directive_is_suppressed_across_deltas_and_completion() {
        let mut stream = Stream::default();
        stream.begin("turn-1");
        let mut notify = |name: &str, params: Value| {
            stream.notification("t", name, &params).unwrap().unwrap()
        };
        assert!(notify(
            "item/agentMessage/delta",
            json!({"threadId":"t","turnId":"turn-1","itemId":"m1","delta":"::browser-complete{title=\""})
        )
        .is_empty());
        assert!(notify(
            "item/agentMessage/delta",
            json!({"threadId":"t","turnId":"turn-1","itemId":"m1","delta":"Prepared isolated Chinese draft\"}"})
        )
        .is_empty());
        assert!(notify(
            "item/completed",
            json!({"threadId":"t","turnId":"turn-1","item":{
                "id":"m1",
                "type":"agentMessage",
                "phase":"commentary",
                "text":"::browser-complete{title=\"Prepared isolated Chinese draft\"}"
            }})
        )
        .is_empty());

        // Normal text starting with ':' flushes immediately once it diverges from the directive prefix.
        let flushed = notify(
            "item/agentMessage/delta",
            json!({"threadId":"t","turnId":"turn-1","itemId":"m2","delta":":: 普通说明"})
        );
        assert!(matches!(
            flushed.as_slice(),
            [Event::MessageDelta { item_id, text, .. }] if item_id == "m2" && text == ":: 普通说明"
        ));
    }

    #[test]
    fn review_has_one_visible_turn_and_one_verified_interrupt_target() {
        for outcome in ["completed", "interrupted", "failed"] {
            let mut stream = Stream::default();
            let frame = |s: &mut Stream, method, params: Value| {
                s.notification("t", method, &params).unwrap().unwrap_or_default()
            };
            let entered = json!({"threadId":"t","turnId":"review",
                "item":{"id":"e","type":"enteredReviewMode","review":"current changes"}});
            let first = frame(&mut stream, "item/started", entered.clone());
            assert!(matches!(first.as_slice(), [Event::TurnStarted { turn_id }] if turn_id == "review"));
            assert!(stream.begin_review("review").is_none());
            frame(&mut stream, "item/completed", entered);
            let start = json!({"threadId":"t","turn":{"id":"exec","status":"inProgress"}});
            let live = json!({"turns":[start["turn"]]});
            assert!(stream.review_execution("review", &live).is_none());
            assert!(frame(&mut stream, "turn/started", start).is_empty());
            assert_eq!(stream.review_execution("review", &live).as_deref(), Some("exec"));
            assert!(stream.review_execution("review", &json!({"turns":[
                {"id":"exec","status":"inProgress"}, {"id":"other","status":"inProgress"}
            ]})).is_none());
            for item in [json!({"type":"exitedReviewMode","id":"x","review":"draft"}),
                         json!({"type":"agentMessage","id":"a","text":"result"})] {
                assert!(frame(&mut stream, "item/completed", json!({
                    "threadId":"t","turnId":"review","item":item
                })).is_empty());
            }
            let end = frame(&mut stream, "turn/completed", json!({
                "threadId":"t","turn":{"id":"review","status":outcome}
            }));
            assert!(matches!(end.last(), Some(Event::TurnEnded { turn_id, .. }) if turn_id == "review"));
            if outcome == "completed" {
                assert!(matches!(end.as_slice(), [Event::MessageDone { text, .. }, _] if text == "result"));
            } else {
                assert_eq!(end.len(), 1);
            }
            assert!(!stream.reviewing() && stream.root.is_none());
            assert!(stream.begin("next").is_some());
        }
    }
}

#[cfg(test)]
mod usage_projection {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_current_thread_and_turn_project_cumulative_counts_once() {
        let mut stream = Stream::default();
        stream.restore(&json!([{"id":"history","status":"completed"}]));
        stream.begin("active");
        let sample = json!({"threadId":"thread","turnId":"active","tokenUsage":{
            "last":{"inputTokens":15,"cachedInputTokens":2,"outputTokens":3,"reasoningOutputTokens":1,"totalTokens":18},
            "total":{"inputTokens":150,"cachedInputTokens":20,"outputTokens":30,"reasoningOutputTokens":10,"totalTokens":180},
            "modelContextWindow":100000}});
        let project = |stream: &mut Stream, params: &Value| {
            stream
                .notification("thread", "thread/tokenUsage/updated", params)
                .unwrap()
                .unwrap_or_default()
        };
        for (key, value) in [
            ("threadId", "foreign"),
            ("turnId", "history"),
            ("turnId", "other"),
            ("turnId", ""),
        ] {
            let mut stale = sample.clone();
            stale[key] = json!(value);
            assert!(project(&mut stream, &stale).is_empty());
        }
        for bad in [
            json!([0, 0]),
            json!([-1, 2]),
            json!([null, 2]),
            json!([u64::MAX, 1]),
        ] {
            let mut invalid = sample.clone();
            invalid["tokenUsage"]["total"] = json!({"inputTokens":bad[0],"outputTokens":bad[1]});
            assert!(project(&mut stream, &invalid).is_empty());
        }
        assert_eq!(
            project(&mut stream, &sample),
            [Event::UsageUpdated {
                input_tokens: 150,
                output_tokens: 30
            }]
        );
        assert!(project(&mut stream, &sample).is_empty());
        stream
            .notification(
                "thread",
                "turn/completed",
                &json!({"threadId":"thread","turn":{"id":"active","status":"completed"}}),
            )
            .unwrap();
        stream.begin("next");
        let mut late = sample;
        late["tokenUsage"]["total"]["inputTokens"] = json!(200);
        assert!(project(&mut stream, &late).is_empty());
    }
}
