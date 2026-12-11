//! Card-level handoff, separate from the existing worker mode selection command.
use serde::{Deserialize, Serialize};

use crate::owner::ConversationMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchRequest {
    pub mode: ConversationMode,
    pub allow_stop: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchOutcome {
    pub mode: ConversationMode,
    pub stopped_tasks: bool,
    pub backfill: BackfillStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackfillStatus {
    NotNeeded,
    Applied,
    HistoryAvailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwitchError {
    NeedsConfirmation {
        pending: bool,
        running: bool,
    },
    WaitingForIdentity,
    StopUnconfirmed,
    RolledBack {
        new_engine: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stopped_tasks: bool,
    },
    RecoveryFailed {
        old_engine: String,
        new_engine: String,
    },
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SwitchActivity {
    pub(crate) generation: String,
    pub(crate) pending: bool,
    pub(crate) running: bool,
}
