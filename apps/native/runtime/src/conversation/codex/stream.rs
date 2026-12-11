use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use super::super::AdapterError;
use super::super::{ConversationEvent as Event, MessageRole, ToolStatus, TurnEndReason};
use super::process::failure;

pub(in crate::conversation) const COMPACTION_ITEM_PREFIX: &str = "matou:codex:compaction:";

#[derive(Default)]
pub(super) struct Stream {
    pub(super) root: Option<String>,
    pub(super) turns_started: u64,
    pub(super) completed_turns: HashSet<String>,
    pub(super) completed_items: HashSet<String>,
    started_tools: HashMap<String, Value>,
    historical_turns: HashSet<String>,
    terminals: BTreeMap<String, Terminal>,
    background_agents: HashSet<String>,
    compactions: u64,
}

struct Terminal {
    process_id: String,
    turn_id: String,
    detached: bool,
}

impl Stream {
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
        Some(Event::TurnStarted { turn_id: id.into() })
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
            "turn/started" => {
                events.extend(self.begin(field(&params["turn"], "id")?));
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
                        self.root = None;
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
            "item/agentMessage/delta" => {
                let item_id = field(params, "itemId")?;
                if !self.completed_items.contains(item_id) {
                    events.push(Event::MessageDelta {
                        turn_id: field(params, "turnId")?.into(),
                        item_id: item_id.into(),
                        text: field(params, "delta")?.into(),
                    });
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
                self.compactions += 1;
                events.push(Event::MessageDone {
                    turn_id: field(params, "turnId")?.into(),
                    item_id: format!("{COMPACTION_ITEM_PREFIX}{}", self.compactions),
                    role: MessageRole::System,
                    text: String::new(),
                });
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
        match kind {
            "userMessage" | "agentMessage" => {
                if completed {
                    let (role, text) = if kind == "agentMessage" {
                        (MessageRole::Assistant, field(item, "text")?.to_owned())
                    } else {
                        let text = item["content"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|part| part["type"] == "text")
                            .filter_map(|part| part["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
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
            | "plan"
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
            // The dedicated thread/compacted notification owns the timeline marker.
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
