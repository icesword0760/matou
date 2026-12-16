mod adapter;
pub(super) mod async_questions;
mod approval;
mod process;
pub mod protocol;
mod questions;
mod requests;
mod settings;
mod stream;

/// Only a native image block represents a photo. A typed "[图片]" stays text.
/// A path or external URL is never a request to read or fetch the image.
pub(super) fn is_image(part: &serde_json::Value) -> bool {
    matches!(part["type"].as_str(), Some("image" | "localImage"))
}

pub(super) use requests::{DELIVERY_UNKNOWN, answer_was_not_written};

pub use adapter::{AccountCandidate, CodexAdapter, PathDestination};
pub(crate) use adapter::{ManagedCodex, Terminal};
#[cfg(test)]
pub(crate) use process::isolated_launch;
pub use process::{AppServer, CodexLaunch, PrivateService};
