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

pub(super) fn permission_fact(
    settings: &Value,
    field: &str,
) -> Option<crate::protocol::PermissionFact> {
    use crate::protocol::{ApprovalPolicy, PermissionFact, Reviewer, SandboxScope};
    let policy = &settings[field];
    let sandbox = match policy["type"].as_str()? {
        "readOnly" => SandboxScope::ReadOnly,
        "workspaceWrite" => {
            let roots = policy["writableRoots"].as_array()?;
            if roots.iter().any(|v| v.as_str().is_none_or(|s| s.trim().is_empty())) {
                return None;
            }
            let exclude_env = policy["excludeTmpdirEnvVar"].as_bool()?;
            let exclude_tmp = policy["excludeSlashTmp"].as_bool()?;
            SandboxScope::Workspace {
                extra_roots: !roots.is_empty(),
                temp: !exclude_env || !exclude_tmp,
            }
        }
        "dangerFullAccess" => SandboxScope::Unrestricted,
        "externalSandbox" => SandboxScope::External,
        _ => return None,
    };
    let approval = match settings["approvalPolicy"].as_str()? {
        "on-request" => ApprovalPolicy::OnRequest,
        "untrusted" => ApprovalPolicy::Untrusted,
        "never" => ApprovalPolicy::Never,
        _ => return None,
    };
    let reviewer = match settings["approvalsReviewer"].as_str()? {
        "user" => Reviewer::User,
        "auto_review" => Reviewer::AutoReview,
        "guardian_subagent" => Reviewer::Guardian,
        _ => return None,
    };
    let plan = match settings.get("collaborationMode") {
        None | Some(Value::Null) => false,
        Some(mode) => match mode["mode"].as_str()? {
            "plan" => true,
            "default" => false,
            _ => return None,
        },
    };
    Some(PermissionFact::Codex { sandbox, approval, reviewer, plan })
}
