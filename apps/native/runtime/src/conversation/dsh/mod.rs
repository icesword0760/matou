use serde_json::Value;

mod adapter;
mod launch;
pub mod protocol;

pub use adapter::DshAdapter;
pub use launch::DshLaunch;
pub use protocol::{DshInbound, DshOutbound, ProtocolError, RequestId};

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
