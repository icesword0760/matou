//! Older ACP servers may send an unknown slash command to the model.
//! Require both the verified server build and its current raw announcement.
use super::InitializeResponse;
use crate::protocol::CommandSource;
use serde_json::Value;

#[derive(Clone, Copy)]
pub(in crate::conversation::antigravity) enum ServerBuild {
    V1_5_27,
    V1_5_31,
    V1_5_32,
}

impl ServerBuild {
    pub(super) fn supported(init: &InitializeResponse) -> Option<Self> {
        let info = init.agent_info.as_ref()?;
        if info.name != "Antigravity ACP Server" { return None; }
        Self::parse(&info.version)
    }

    pub(in crate::conversation::antigravity) fn parse(version: &str) -> Option<Self> {
        match version {
            "1.5.27" => Some(Self::V1_5_27),
            "1.5.31" => Some(Self::V1_5_31),
            "1.5.32" => Some(Self::V1_5_32),
            _ => None,
        }
    }

    pub(in crate::conversation::antigravity) fn supports_handoff(self) -> bool {
        matches!(self, Self::V1_5_27 | Self::V1_5_32)
    }

    pub(in crate::conversation::antigravity) fn source(
        self, name: &str, entries: &[Value], revision: u64,
    ) -> CommandSource {
        match name {
            "compact" if builtin(entries, name, COMPACT) => CommandSource::AntigravityCompact { revision },
            "plan" if builtin(entries, name, "Plan carefully before executing a task.") =>
                CommandSource::AntigravityPlan { revision },
            "goal" if matches!(self, Self::V1_5_32) && revision != 0
                && builtin(entries, name, "Run until the specified goal is completely finished.") =>
                CommandSource::NativeGoal(crate::protocol::GoalView::native(revision.to_string(),false)),
            "usage" if matches!(self, Self::V1_5_31 | Self::V1_5_32)
                && builtin(entries, name, "Show session token usage and account quota") =>
                CommandSource::AntigravityUsage { revision },
            _ => CommandSource::Session,
        }
    }
}

const COMPACT: &str = "Compact the conversation now (summarize history to free up the context window).";

// Check before the display list removes duplicates. A workspace skill
// may shadow a built-in of the same name.
fn builtin(entries: &[Value], name: &str, description: &str) -> bool {
    let mut hits = entries.iter().filter(|entry| entry["name"].as_str()
        .is_some_and(|s| s.trim().trim_start_matches('/').eq_ignore_ascii_case(name)));
    hits.next().is_some_and(|entry| {
        entry["name"] == name && entry["description"] == description
            && entry.as_object().is_some_and(|obj| obj.keys().all(|key| matches!(key.as_str(), "name" | "description")))
    }) && hits.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn announced(entries: &[Value]) -> bool {
        matches!(ServerBuild::V1_5_27.source("compact", entries, 1),
            CommandSource::AntigravityCompact { .. })
    }

    #[test]
    fn only_the_single_verified_builtin_is_actionable() {
        let native = json!({"name":"compact","description":"Compact the conversation now (summarize history to free up the context window)."});
        assert!(announced(std::slice::from_ref(&native)));
        for alias in ["compact", "Compact", "/compact"] {
            assert!(!announced(&[native.clone(), json!({"name":alias,"description":"project skill"})]));
        }
        let mut hidden = native;
        hidden["hidden"] = json!(true);
        assert!(!announced(&[hidden]));
    }
}
