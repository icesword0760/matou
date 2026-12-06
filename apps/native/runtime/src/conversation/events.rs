use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum ProviderId {
    Claude,
    Codex,
    Antigravity,
    Dsh,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventMeta {
    pub provider: ProviderId,
    pub card_id: String,
    pub session_id: String,
    pub generation: u64,
    pub sequence: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EventEnvelope {
    pub meta: EventMeta,
    pub event: ConversationEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ConversationEvent {
    Ready,
    TurnStarted {
        turn_id: String,
    },
    MessageDelta {
        turn_id: String,
        item_id: String,
        text: String,
    },
    MessageDone {
        turn_id: String,
        item_id: String,
        role: MessageRole,
        text: String,
    },
    ToolStarted {
        tool_id: String,
        item_id: String,
        name: String,
        input: Value,
    },
    ToolOutput {
        tool_id: String,
        chunk: String,
    },
    ToolEnded {
        tool_id: String,
        status: ToolStatus,
        output: Option<Value>,
    },
    ApprovalRequested {
        request_id: String,
        tool: String,
        input: Value,
        options: Vec<ApprovalOption>,
        #[serde(default)]
        supports_updated_input: bool,
    },
    QuestionRequested {
        request_id: String,
        questions: Vec<Question>,
        #[serde(default)]
        cancel_supported: bool,
    },
    RequestResolved {
        request_id: String,
        outcome: RequestOutcome,
    },
    BackgroundTaskStarted {
        task_id: String,
        parent_turn_id: String,
    },
    BackgroundTaskEnded {
        task_id: String,
        status: ToolStatus,
    },
    UsageUpdated {
        input_tokens: u64,
        output_tokens: u64,
    },
    TurnEnded {
        turn_id: String,
        reason: TurnEndReason,
    },
    Error {
        code: String,
        message: String,
        retryable: bool,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RequestOutcome {
    Answered,
    Cancelled,
    Expired,
    DeliveryUnknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum MessageRole {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ToolStatus {
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TurnEndReason {
    Completed,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalOption {
    pub id: String,
    pub label: String,
    pub kind: ApprovalOptionKind,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ApprovalOptionKind {
    Allow,
    Deny,
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Question {
    pub id: String,
    pub prompt: String,
    pub options: Vec<QuestionOption>,
    pub multiple: bool,
    pub allow_free_text: bool,
    #[serde(default = "required_by_default")]
    pub required: bool,
}

fn required_by_default() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
}
