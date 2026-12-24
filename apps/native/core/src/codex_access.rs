//! Built-in sandbox profiles whose effective policy we can verify exactly.
//! The local client, not this type, decides which profiles are available.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum CodexProfile {
    ReadOnly,
    Workspace,
    Unrestricted,
    FullAccess,
}

impl CodexProfile {
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            ":read-only" => Some(Self::ReadOnly),
            ":workspace" => Some(Self::Workspace),
            ":danger-full-access" => Some(Self::Unrestricted),
            ":full-access" => Some(Self::FullAccess),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::ReadOnly => ":read-only",
            Self::Workspace => ":workspace",
            Self::Unrestricted => ":danger-full-access",
            Self::FullAccess => ":full-access",
        }
    }

    pub fn cli_profile_id(self) -> &'static str {
        match self {
            Self::ReadOnly => ":read-only",
            Self::Workspace => ":workspace",
            Self::Unrestricted | Self::FullAccess => ":danger-full-access",
        }
    }

    pub fn approval(self) -> &'static str {
        match self {
            Self::FullAccess => "never",
            Self::ReadOnly | Self::Workspace | Self::Unrestricted => "on-request",
        }
    }

    pub fn sandbox(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Workspace => "workspace-write",
            Self::Unrestricted | Self::FullAccess => "danger-full-access",
        }
    }

    pub fn policy(self) -> Value {
        match self {
            Self::ReadOnly => json!({"type":"readOnly","networkAccess":false}),
            Self::Workspace => json!({"type":"workspaceWrite","writableRoots":[],
                "networkAccess":false,"excludeTmpdirEnvVar":false,"excludeSlashTmp":false}),
            Self::Unrestricted | Self::FullAccess => json!({"type":"dangerFullAccess"}),
        }
    }

    pub fn read_scope(self) -> Option<String> {
        (self == Self::ReadOnly).then(|| format!("{:x}", Sha256::digest(br#"{"type":"readOnly"}"#)))
    }

    pub fn network(self) -> Option<bool> {
        // No separate network flag is reported for dangerFullAccess.
        (!matches!(self, Self::Unrestricted | Self::FullAccess)).then_some(false)
    }

    fn stored_scope(self) -> Value {
        match self {
            Self::ReadOnly => json!("ReadOnly"),
            Self::Workspace => json!({"Workspace":{"extra_roots":false,"temp":true}}),
            Self::Unrestricted | Self::FullAccess => json!("Unrestricted"),
        }
    }

    fn stored_approval(self) -> &'static str {
        match self {
            Self::FullAccess => "Never",
            Self::ReadOnly | Self::Workspace | Self::Unrestricted => "OnRequest",
        }
    }

    pub(crate) fn verified(facts: &Value) -> Option<Self> {
        let p = &facts["permission"]["Codex"];
        if facts["provider"] != "Codex"
            || facts["confirmed"] != true
            || facts["source"] != "Reply"
            || p["reviewer"] != "User"
            || !p["plan"].is_boolean()
        {
            return None;
        }
        [
            Self::ReadOnly,
            Self::Workspace,
            Self::Unrestricted,
            Self::FullAccess,
        ]
        .into_iter()
        .find(|profile| {
            p["approval"] == profile.stored_approval()
                && p["sandbox"] == profile.stored_scope()
                && facts["network"] == json!(profile.network())
                && facts["read_scope"] == json!(profile.read_scope())
        })
    }

    pub(crate) fn store(self, facts: &mut Value) {
        facts["permission"]["Codex"]["sandbox"] = self.stored_scope();
        facts["permission"]["Codex"]["approval"] = json!(self.stored_approval());
        facts["network"] = json!(self.network());
        if let Some(scope) = self.read_scope() {
            facts["read_scope"] = json!(scope);
        } else if let Some(object) = facts.as_object_mut() {
            object.remove("read_scope");
        }
    }
}
