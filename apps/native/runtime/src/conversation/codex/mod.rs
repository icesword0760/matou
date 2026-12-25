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

/// Recognizes internal Computer-Use completion markers (`::browser-complete{title="..."}`)
/// that signal a browser stretch ended and are never user-facing assistant replies.
pub(super) fn is_browser_complete_directive(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.len() > 1000 {
        return false;
    }
    let Some(inner) = trimmed
        .strip_prefix("::browser-complete{title=\"")
        .and_then(|rest| rest.strip_suffix("\"}"))
    else {
        return false;
    };
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            if matches!(ch, '\n' | '\r') {
                return false;
            }
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' | '\n' | '\r' => return false,
            _ => {}
        }
    }
    !escaped
}

/// Returns true while a streaming delta buffer could still resolve into a complete
/// `::browser-complete{title="..."}` marker and should be held back from UI deltas.
pub(super) fn could_be_browser_complete_directive_prefix(text: &str) -> bool {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return text.len() <= 64;
    }
    if trimmed.len() > 1000 || trimmed.contains(['\n', '\r']) {
        return false;
    }
    const PREFIX: &str = "::browser-complete{title=\"";
    if trimmed.len() < PREFIX.len() {
        return PREFIX.starts_with(trimmed);
    }
    let Some(after_prefix) = trimmed.strip_prefix(PREFIX) else {
        return false;
    };
    let mut escaped = false;
    let mut closed_quote_at = None;
    for (idx, ch) in after_prefix.char_indices() {
        if let Some(quote_idx) = closed_quote_at {
            let tail = after_prefix[quote_idx + 1..].trim_end();
            return tail.is_empty() || tail == "}";
        }
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => closed_quote_at = Some(idx),
            _ => {}
        }
    }
    if let Some(quote_idx) = closed_quote_at {
        let tail = after_prefix[quote_idx + 1..].trim_end();
        return tail.is_empty() || tail == "}";
    }
    true
}

pub(super) use requests::{DELIVERY_UNKNOWN, answer_was_not_written};

pub use adapter::{AccountCandidate, CodexAdapter, PathDestination};
pub(crate) use adapter::{ManagedCodex, Terminal};
#[cfg(test)]
pub(crate) use process::isolated_launch;
pub use process::{AppServer, CodexLaunch, PrivateService};
