use serde_json::{Value, json};

use super::super::AdapterError;

#[derive(Default)]
pub(super) struct PermissionSettings {
    approval: Option<&'static str>,
    sandbox: Option<(&'static str, &'static str)>,
    reviewer: Option<&'static str>,
}

impl PermissionSettings {
    pub(super) fn parse(mode: &str) -> Result<Self, AdapterError> {
        let preset = crate::codex_permissions::normalize_mode(mode).unwrap_or(mode);
        let settings = match preset {
            "default" => Self::default(),
            "untrusted" => Self {
                approval: Some("untrusted"),
                ..Self::default()
            },
            "on-request" => Self {
                approval: Some("on-request"),
                ..Self::default()
            },
            "never" => Self {
                approval: Some("never"),
                ..Self::default()
            },
            "askForApproval" => Self {
                approval: Some("on-request"),
                sandbox: Some(("workspace-write", "workspaceWrite")),
                reviewer: Some("user"),
            },
            "readOnly" => Self {
                approval: Some("on-request"),
                sandbox: Some(("read-only", "readOnly")),
                reviewer: Some("user"),
            },
            "fullAccess" => Self {
                approval: Some("never"),
                sandbox: Some(("danger-full-access", "dangerFullAccess")),
                reviewer: None,
            },
            "approveForMe" => Self {
                approval: Some("on-request"),
                sandbox: Some(("workspace-write", "workspaceWrite")),
                reviewer: Some("auto_review"),
            },
            _ => return Err(AdapterError::unsupported("Codex approval policy")),
        };
        Ok(settings)
    }

    pub(super) fn apply(&self, params: &mut Value, turn: bool) {
        if let Some(approval) = self.approval {
            params["approvalPolicy"] = json!(approval);
        }
        if let Some(reviewer) = self.reviewer {
            params["approvalsReviewer"] = json!(reviewer);
        }
        if let Some((sandbox, policy)) = self.sandbox {
            if turn {
                params["sandboxPolicy"] = json!({"type":policy});
            } else {
                params["sandbox"] = json!(sandbox);
            }
        }
    }
}
