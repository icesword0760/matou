use std::collections::HashSet;

use serde_json::Value;

use super::super::AdapterError;
use super::super::{ConversationEvent as Event, MessageRole, ToolStatus, TurnEndReason};
use super::process::failure;

pub(in crate::conversation) const COMPACTION_ITEM_PREFIX: &str = "matou:codex:compaction:";

#[derive(Default)]
pub(super) struct Stream {
    pub(super) root: Option<String>,
    pub(super) completed_turns: HashSet<String>,
    pub(super) completed_items: HashSet<String>,
    started_tools: HashSet<String>,
    background_agents: HashSet<String>,
    compactions: u64,
}

impl Stream {
    pub(super) fn notification(
        &mut self,
        thread: &str,
        method: &str,
        params: &Value,
    ) -> Result<Option<Vec<Event>>, AdapterError> {
        if params["threadId"].as_str() != Some(thread) {
            return Ok(None);
        }
        let mut events = Vec::new();
        match method {
            "turn/started" => {
                let id = field(&params["turn"], "id")?;
                if !self.completed_turns.contains(id) && self.root.is_none() {
                    self.root = Some(id.into());
                    events.push(Event::TurnStarted { turn_id: id.into() });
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
                        self.root = None;
                    }
                    events.push(Event::TurnEnded {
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
                if self.started_tools.contains(tool_id) && !self.completed_items.contains(tool_id) {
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
            | "reasoning"
            | "collabAgentToolCall" => {
                let name = item["tool"].as_str().unwrap_or(kind);
                if self.started_tools.insert(id.into()) {
                    events.push(Event::ToolStarted {
                        tool_id: id.into(),
                        item_id: id.into(),
                        name: name.into(),
                        input: item.clone(),
                    });
                }
                if completed {
                    events.push(Event::ToolEnded {
                        tool_id: id.into(),
                        status: tool_status(item),
                        output: Some(item.clone()),
                    });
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
