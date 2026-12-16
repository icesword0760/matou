//! The dialog and the owner derive exactly the same target from the bound
//! draft. No custom RPC, extra shell arguments or trailing task is accepted.
use super::Binding;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum ReviewAccess {
    Ready(String),
    SandboxUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ReviewTarget {
    UncommittedChanges,
    BaseBranch { branch: String },
    Commit { sha: String },
    Custom { instructions: String },
}

impl Binding {
    pub fn review_target(&self, text: &str) -> Option<ReviewTarget> {
        use ReviewTarget::*;
        if self.key.id != "codex-review" || self.key.source != "review/start" || self.follow_up {
            return None;
        }
        let Some(token) = &self.token else {
            // A menu action cannot silently include the user's draft.
            return (self.consume == (0..0) && self.args == (0..0)).then_some(UncommittedChanges);
        };
        if text.get(token.clone()) != Some("/review")
            || !text[..token.start].trim().is_empty()
            || self.consume != (0..text.len())
            || text.contains(['\n', '\r', '\0'])
        {
            return None;
        }
        let tail = &text[token.end..];
        if !tail.is_empty() && !tail.starts_with(char::is_whitespace)
            || self.args != (text.len() - tail.trim_start().len()..text.len())
        {
            return None;
        }
        let args = tail.trim();
        if args.is_empty() || args == "--uncommitted" {
            return Some(UncommittedChanges);
        }
        if let Some(branch) = args.strip_prefix("--base ").map(str::trim) {
            if branch.len() > 255
                || branch.starts_with('-')
                || branch.ends_with('.')
                || branch.contains("..")
                || branch
                    .split('/')
                    .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
                || !branch
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-._/".contains(c))
            {
                return None;
            }
            return Some(BaseBranch {
                branch: branch.into(),
            });
        }
        if let Some(sha) = args.strip_prefix("--commit ").map(str::trim) {
            return ((7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| Commit { sha: sha.into() });
        }
        (!args.starts_with(['-', '/']) && args.len() <= 4096 && !args.chars().any(char::is_control))
            .then(|| Custom {
                instructions: args.into(),
            })
    }
}
