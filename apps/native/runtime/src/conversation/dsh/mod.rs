use serde_json::Value;

mod adapter;
pub(crate) mod handoff;
mod launch;
pub mod protocol;

pub use adapter::DshAdapter;
pub use launch::DshLaunch;
pub use protocol::{DshInbound, DshOutbound, ProtocolError, RequestId};

// The SDK treats every whitespace-delimited /name in a user message as a
// possible invocation. A checked request can carry only one such token.
pub(crate) fn skill_name(name: &str) -> bool {
    name.split('-').all(|part| !part.is_empty()
        && part.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

// Goal-driver messages contain generated instructions. Render only the
// user's objective, once, using the matching goal revision from the log.
pub(crate) fn goal_label(saved: &Value, source: &Value) -> Option<String> {
    if source["kind"] != "goal" || source["round"] != 1
        || saved["phase"] != "active" || saved["id"].as_str()?.is_empty()
        || saved["id"] != source["goalId"] || saved["revision"].as_u64()? == 0
        || saved["revision"] != source["revision"] { return None; }
    let text = saved["objective"].as_str()?.trim();
    (!text.is_empty() && text.len() <= 64 * 1024).then(|| format!("/goal {text}"))
}

pub const INITIALIZE: &str = "initialize";
pub const SESSION_PROMPT: &str = "session/prompt";
pub const SESSION_QUERY: &str = "session/query";
pub const SESSION_RESUME: &str = "session/resume";
pub const SESSION_WAIT: &str = "session/wait";
pub const SHUTDOWN: &str = "shutdown";

pub const APPROVAL_REQUEST: &str = "approval/request";
pub const USER_QUESTION_ASK: &str = "user-question/ask";

pub const SESSION_EVENT: &str = "session.event";
pub const SESSION_STATUS: &str = "session.status";
pub const SESSION_QUERY_COMPLETED: &str = "session.query.completed";
pub const USER_QUESTION_CANCELLED: &str = "user-question.cancelled";
pub const SUBAGENT_STARTED: &str = "subagent.started";
pub const SUBAGENT_FINISHED: &str = "subagent.finished";

pub(crate) fn content_text(content: &Value) -> String {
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

pub(crate) fn user_content_text(content: &Value) -> String {
    match content.as_array() {
        Some(blocks) => blocks.iter().filter_map(|block| match block["type"].as_str() {
            Some("image") => Some("[图片]"),
            None | Some("text") => block["text"].as_str(),
            _ => None,
        }).collect(),
        None => content_text(content),
    }
}

#[cfg(test)]
mod checked_tests;
