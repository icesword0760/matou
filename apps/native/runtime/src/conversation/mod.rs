mod adapter;
pub mod antigravity;
pub mod claude;
pub mod codex;
mod controller;
pub mod dsh;
mod events;
#[cfg(any(test, feature = "conversation-fake"))]
pub mod fake;
pub mod history;
pub mod launch;
mod process_groups;
pub mod provider;
mod requests;
mod state;
pub mod terminal_relaunch;
mod timeline;
mod worker;

pub use adapter::*;
pub use controller::{ControllerError, SwitchTarget};
pub use events::*;
pub use process_groups::{
    ProcessGroup, ProcessGroupId, ProcessGroupMember, ProcessGroupStatus, one_line,
};
pub use requests::*;
pub use state::*;
pub use timeline::*;
pub use worker::*;

pub mod switching;
