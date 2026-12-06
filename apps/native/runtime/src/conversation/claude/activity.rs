use std::collections::HashSet;

use serde_json::Value;

use super::super::{ConversationEvent, ToolStatus};

type TaskKey = (String, Option<String>);

#[derive(Default)]
pub(super) struct BackgroundTasks {
    active: HashSet<TaskKey>,
}

impl BackgroundTasks {
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub fn observe(
        &mut self,
        frame: &Value,
        parent_turn: Option<&str>,
    ) -> Option<ConversationEvent> {
        let task = frame["task_id"].as_str()?;
        let run = frame["run_id"].as_str();
        let key = (task.to_owned(), run.map(str::to_owned));
        let kind = frame["subtype"].as_str()?;
        let patch = &frame["patch"];
        let status = match kind {
            "task_notification" => status(&frame["status"]),
            "task_updated" => status(&patch["status"]),
            _ => None,
        };
        if let Some(status) = status {
            let key = if run.is_none() && !self.active.contains(&key) {
                self.active
                    .iter()
                    .filter(|(id, _)| id == task)
                    .max()
                    .cloned()
                    .unwrap_or(key)
            } else {
                key
            };
            return self
                .active
                .take(&key)
                .map(|key| ConversationEvent::BackgroundTaskEnded {
                    task_id: event_id(key),
                    status,
                });
        }
        let starts_background = match kind {
            "task_started" => frame["is_backgrounded"] != false,
            "task_updated" => patch["is_backgrounded"] == true,
            _ => false,
        };
        if starts_background && frame["ambient"] != true && self.active.insert(key.clone()) {
            return Some(ConversationEvent::BackgroundTaskStarted {
                task_id: event_id(key),
                parent_turn_id: parent_turn.unwrap_or(task).into(),
            });
        }
        None
    }
}

fn event_id((task, run): TaskKey) -> String {
    match run {
        Some(run) => format!("{task}@{run}"),
        None => task,
    }
}

fn status(value: &Value) -> Option<ToolStatus> {
    match value.as_str()? {
        "completed" => Some(ToolStatus::Succeeded),
        "failed" => Some(ToolStatus::Failed),
        "stopped" | "killed" => Some(ToolStatus::Cancelled),
        _ => None,
    }
}
