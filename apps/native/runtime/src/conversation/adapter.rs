use std::{fmt, path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{EventEnvelope, EventMeta, ProviderId};

mod checked;
pub use checked::*;

/// Read from the worker that owns the current local session. A path is a
/// literal text block. An original image needs a separate capability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceInput {
    pub(crate) session: String,
    /// User-visible destination. The live grant is keyed separately by the connection and route.
    pub(crate) label: String,
    pub(crate) images: bool,
}

/// Per-worker cancellation only for startup and catalog reads. Accepted sends,
/// provider acknowledgements and stop confirmation still use their own deadlines.
#[derive(Clone, Default)]
pub struct ShutdownSignal(
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) std::sync::Arc<super::session_process::ReclaimRegistry>,
);

impl ShutdownSignal {
    /// Register independent transport ownership for a remote-only adapter.
    /// The probe must perform a fresh stop request/readback, returning false
    /// only for an explicit remote stop_unconfirmed response after disconnect.
    pub fn register_remote_reclaim(
        &self,
        disconnect: impl Fn() -> std::io::Result<()> + Send + Sync + 'static,
        probe_stopped: impl Fn() -> std::io::Result<bool> + Send + Sync + 'static,
    ) -> std::io::Result<()> {
        self.1.register_remote(disconnect, probe_stopped)
    }

    pub(super) fn request(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn requested(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(super) fn wait_slice(&self, remaining: Duration) -> Result<Duration, AdapterError> {
        if self.requested() {
            return Err(AdapterError {
                code: "worker_closing".into(),
                message: "Conversation worker is closing".into(),
                retryable: false,
            });
        }
        Ok(remaining.min(Duration::from_millis(100)))
    }
}

pub trait Adapter: Send {
    /// Read a verified local skill as text without invoking it.
    fn mcp_inventory(&mut self)->Option<Vec<crate::protocol::McpServer>> {None}
    fn skill_text(&mut self, _name:&str, _ticket:&str) -> Option<String> {None}
    fn reload_skills(&mut self) -> bool {false}

    /// Supply a frozen, provider-verified boundary before the first Start.
    /// Resume never replays a fork or replaces its original thread.
    fn fork_from(&mut self, _source: &str, _through: &str) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("Native history branch"))
    }

    fn set_shutdown_signal(&mut self, _signal: ShutdownSignal) {}

    /// Private history is paired with the exact Ready event of this resume.
    fn subscribe_resume_history(&mut self) -> Option<std::sync::mpsc::Receiver<super::history::ResumeHistory>> {
        None
    }

    /// Tags newly received source frames with the generation of their run.
    /// Frames already queued retain their original metadata.
    fn set_generation(&mut self, generation: u64);
    fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError>;
    fn resume(&mut self, session_id: String) -> Result<String, AdapterError>;
    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError>;
    /// Overrides must verify the live connection and target before writing.
    /// Never retry a rejected control as a message or a general query.
    fn refresh_model_options(&mut self) -> Result<(), AdapterError> {
        Err(AdapterError::unsupported("refresh_model_options"))
    }
    /// Workers poll for completions while accepting input. Providers with a
    /// slow catalog can start a read and publish the result on a later poll.
    fn model_read_pending(&self) -> bool {
        false
    }
    fn request_model_options(&mut self) -> Result<(), AdapterError> {
        self.refresh_model_options()
    }
    fn restore_facts(&self) -> Option<super::restore::RestoreFacts> { None }
    /// Runtime-only path from the owning thread handshake. Never sent to the desktop.
    fn codex_rollout(&self) -> Option<&std::path::Path> { None }
    fn permission_fact(&self) -> Option<crate::protocol::PermissionFact> {
        None
    }
    fn speed_options(&self) -> Option<crate::protocol::ModelOptions> {
        None
    }
    fn reasoning_options(&self) -> Option<crate::protocol::ModelOptions> {
        None
    }
    fn model_options(&self) -> Option<crate::protocol::ModelOptions> {
        None
    }
    fn model_result(&self, _op: &CheckedOperation) -> Option<crate::protocol::OperationOutcome> {
        Some(crate::protocol::OperationOutcome::Rejected)
    }
    fn material_result(&self, _op: &CheckedOperation) -> Option<crate::protocol::OperationOutcome> {
        None
    }
    /// Worker-only idle readback. A provider name or launch plan grants nothing.
    fn path_destination(&mut self) -> Option<super::codex::PathDestination> { None }
    fn workspace_input(&self) -> Option<WorkspaceInput> { None }
    /// Changes when a previously authorized destination can no longer be used.
    fn material_scope(&self) -> String { String::new() }
    fn supports_materials(&self) -> bool {
        false
    }
    fn supports_steer(&self) -> bool {
        false
    }
    fn feedback_ready(&self) -> bool {
        false
    }
    fn review_ready(&self) -> bool {
        false
    }
    fn codex_profiles(&self) -> &[crate::protocol::CodexProfile] {
        &[]
    }
    fn codex_plan_change(&self) -> bool {
        false
    }
    fn codex_goal(&self) -> Option<&crate::protocol::GoalView> {
        None
    }
    fn supports_interrupt(&self) -> bool {
        false
    }
    fn supports_compact(&self) -> bool {
        false
    }
    fn execute_checked(&mut self, _op: &CheckedOperation) -> Result<DispatchAck, AdapterError> {
        Err(AdapterError::unsupported("execute_checked"))
    }
    /// Some providers allocate the message ID only after accepting the turn.
    fn take_message_images(&mut self, _event: &EventEnvelope) -> Option<crate::protocol::SentImages> {
        None
    }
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
    /// Only for an orderly, idle worker close. Resource shutdown still follows.
    fn interrupt_before_close(&mut self) -> Result<(), AdapterError> {
        self.interrupt()
    }
    /// Called on the owning worker only after subscription. Never wait for a reply here.
    fn discovery(&mut self, _retry: bool) -> Option<std::sync::Arc<crate::protocol::Discovery>> {
        None
    }
    fn list_commands(&self) -> Vec<CommandDescriptor>;
    fn set_model(&mut self, model: &str) -> Result<(), AdapterError>;
    fn set_permission_mode(&mut self, mode: &str) -> Result<(), AdapterError>;
    /// Read-only source probe. Never grants permission to launch the target.
    fn preflight_detach(&mut self) -> Option<super::restore::RestoreFacts> { None }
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
