use std::{fmt, path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{EventEnvelope, EventMeta, ProviderId};

pub trait Adapter: Send {
    /// Tags newly received source frames with the generation of their run.
    /// Frames already queued retain their original metadata.
    fn set_generation(&mut self, generation: u64);
    fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError>;
    fn resume(&mut self, session_id: String) -> Result<String, AdapterError>;
    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError>;
    fn answer_approval(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), AdapterError>;
    fn answer_question(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError>;
    fn cancel_question(
        &mut self,
        _meta: &EventMeta,
        _request_id: &str,
    ) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("cancel_question"))
    }
    fn interrupt(&mut self) -> Result<(), AdapterError>;
    fn list_commands(&self) -> Vec<CommandDescriptor>;
    fn set_model(&mut self, model: &str) -> Result<(), AdapterError>;
    fn set_permission_mode(&mut self, mode: &str) -> Result<(), AdapterError>;
    /// Returns success once the engine and its resources have been released.
    fn shutdown(&mut self) -> Result<(), AdapterError>;
    /// Returns complete events within the timeout, even if a source frame is partial.
    /// A zero timeout drains events already available without waiting for input.
    fn poll(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError>;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StartSpec {
    pub provider: ProviderId,
    pub card_id: String,
    pub generation: u64,
    pub cwd: PathBuf,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SendIntent {
    NewTurn,
    SteerCurrent,
    QueueNext,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SendInput {
    pub text: String,
    pub attachments: Vec<String>,
    pub intent: SendIntent,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SendReceipt {
    pub accepted: bool,
    pub destination: SendDestination,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SendDestination {
    NewTurn,
    CurrentTurn,
    NextTurn,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ApprovalDecision {
    Allow {
        option_id: String,
        updated_input: Option<Value>,
    },
    Deny {
        option_id: Option<String>,
        message: Option<String>,
    },
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionAnswer {
    pub question_id: String,
    pub selected_option_ids: Vec<String>,
    pub free_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandDescriptor {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdapterError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl AdapterError {
    pub fn unsupported(action: &str) -> Self {
        Self {
            code: "unsupported".into(),
            message: action.into(),
            retryable: false,
        }
    }
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AdapterError {}
