use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum ProviderId {
    Claude,
    Codex,
    Antigravity,
    Dsh,
}

impl ProviderId {
    /// The worker returns a private snapshot bound to the exact Ready event.
    /// DSH instead freezes its own root transcript, including detached cards.
    pub fn uses_resume_snapshot(self) -> bool {
        matches!(self, Self::Claude | Self::Codex | Self::Antigravity)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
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

pub(super) fn token_counts(value: &Value) -> Option<(u64, u64)> {
    let input = value["inputTokens"].as_u64()?;
    let output = value["outputTokens"].as_u64()?;
    (input.checked_add(output)? > 0).then_some((input, output))
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum AssistantMessagePhase {
    Commentary,
    PartialAnswer,
    FinalAnswer,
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
    /// The native client abandoned one response attempt, not the whole turn.
    ResponseRetry {
        turn_id: String,
        partial_item_id: Option<String>,
    },
    MessageDone {
        turn_id: String,
        item_id: String,
        role: MessageRole,
        text: String,
    },
    /// Optional provider-tagged delivery metadata for an assistant message.
    MessagePhaseRecorded {
        turn_id: String,
        item_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<AssistantMessagePhase>,
        #[serde(default)]
        async_delivery: bool,
    },
    ToolStarted {
        tool_id: String,
        item_id: String,
        name: String,
        input: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activity: Option<ToolActivityMetadata>,
    },
    ToolUpdated {
        tool_id: String,
        name: Option<String>,
        input: Option<Value>,
        activity: Option<ToolActivityMetadata>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_id: Option<String>,
        tool: String,
        input: Value,
        options: Vec<ApprovalOption>,
        #[serde(default)]
        supports_updated_input: bool,
    },
    QuestionRequested {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_id: Option<String>,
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
    ContextUsageUpdated {
        used: u64,
        size: u64,
    },
    CompactionBoundary,
    TurnEnded {
        turn_id: String,
        reason: TurnEndReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// The user stopped the local worker and its exit was confirmed.
    /// A provider's own TurnEnded supersedes this local observation.
    TurnStoppedLocally {
        turn_id: String,
    },
    Error {
        code: String,
        message: String,
        retryable: bool,
    },
}

/// Optional native activity fields for which the display name or input alone
/// is insufficient. ACP load tool rows are retained as history, outside live groups.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolActivityMetadata {
    pub kind: Option<String>,
    pub name: Option<String>,
    pub locations: Vec<String>,
    pub replay: bool,
    pub pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_seconds: Option<u64>,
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
    /// Short category displayed above the prompt. Never used as an answer key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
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

impl Question {
    pub fn distinct_header(&self) -> Option<&String> {
        let prompt = self.prompt.trim().trim_end_matches(['?', '？']).trim_end();
        self.header.as_ref().filter(|label| {
            let category = label.trim().trim_end_matches(['?', '？']).trim_end();
            !category.is_empty() && category != prompt
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionOption {
    pub id: String,
    pub label: String,
    /// Display only. Responses continue to use the native option ID or label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}
