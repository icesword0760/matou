use serde_json::{Value, json};

use super::super::{
    AdapterError, ApprovalDecision, ApprovalOption, ApprovalOptionKind as Kind, RequestOutcome,
};
use super::{process::failure, requests::invalid_answer};

pub(super) struct Approval {
    pub(super) tool: &'static str,
    options: Vec<(ApprovalOption, Value)>,
}

impl Approval {
    pub(super) fn parse(method: &str, params: &Value) -> Result<Self, AdapterError> {
        let tool = match method {
            "item/commandExecution/requestApproval" => "commandExecution",
            "item/fileChange/requestApproval" => "fileChange",
            "item/permissions/requestApproval" => "permissions",
            _ => return Err(AdapterError::unsupported(method)),
        };
        let defaults = json!(["accept", "acceptForSession", "decline", "cancel"]);
        let advertised = &params["availableDecisions"];
        let options = if tool == "permissions" {
            let permissions = &params["permissions"];
            if !permissions.is_object() {
                return Err(failure(
                    "invalid_request",
                    "Missing requested permissions",
                    false,
                ));
            }
            vec![
                option(
                    "accept",
                    "Grant for this turn",
                    Kind::Allow,
                    json!({"permissions":permissions,"scope":"turn"}),
                ),
                option(
                    "acceptForSession",
                    "Grant for this session",
                    Kind::Allow,
                    json!({"permissions":permissions,"scope":"session"}),
                ),
                option(
                    "decline",
                    "Deny",
                    Kind::Deny,
                    json!({"permissions":{},"scope":"turn"}),
                ),
            ]
        } else {
            let decisions = if tool == "commandExecution" && !advertised.is_null() {
                advertised.as_array().ok_or_else(|| {
                    failure("invalid_request", "Invalid availableDecisions", false)
                })?
            } else {
                defaults.as_array().expect("default decisions are an array")
            };
            decisions
                .iter()
                .enumerate()
                .filter_map(|(index, decision)| {
                    if params["kind"] == "humanCommand"
                        && !matches!(decision.as_str(), Some("accept" | "decline" | "cancel"))
                    {
                        return None;
                    }
                    command_option(decision, index, tool == "commandExecution")
                })
                .collect()
        };
        if options.is_empty() {
            return Err(AdapterError::unsupported(
                "No supported Codex approval decision",
            ));
        }
        Ok(Self { tool, options })
    }

    pub(super) fn options(&self) -> Vec<ApprovalOption> {
        self.options
            .iter()
            .map(|(option, _)| option.clone())
            .collect()
    }

    pub(super) fn answer(
        &self,
        decision: ApprovalDecision,
    ) -> Result<(Value, RequestOutcome), AdapterError> {
        use ApprovalDecision::*;
        let (id, kind) = match decision {
            Allow {
                option_id,
                updated_input: None,
            } => (option_id, Kind::Allow),
            Allow { .. } => return Err(AdapterError::unsupported("Codex approval input editing")),
            Deny { option_id, .. } => (option_id.unwrap_or_else(|| "decline".into()), Kind::Deny),
            Cancel if self.tool == "permissions" => {
                return Err(AdapterError::unsupported(
                    "Codex permission grants can be denied, but have no cancel decision",
                ));
            }
            Cancel => ("cancel".into(), Kind::Cancel),
        };
        if id == "postpone" {
            return Err(AdapterError::unsupported("Codex approval postpone"));
        }
        let (_, result) = self
            .options
            .iter()
            .find(|(option, _)| option.id == id && option.kind == kind)
            .ok_or_else(|| invalid_answer("The selected approval decision was not offered"))?;
        let outcome = if kind == Kind::Cancel {
            RequestOutcome::Cancelled
        } else {
            RequestOutcome::Answered
        };
        Ok((result.clone(), outcome))
    }
}

fn command_option(
    decision: &Value,
    index: usize,
    command: bool,
) -> Option<(ApprovalOption, Value)> {
    let result = json!({"decision":decision});
    let (id, label, kind) = match decision.as_str() {
        Some("accept") => ("accept", "Allow once", Kind::Allow),
        Some("acceptForSession") => ("acceptForSession", "Allow for this session", Kind::Allow),
        Some("decline") => ("decline", "Deny", Kind::Deny),
        Some("cancel") => ("cancel", "Cancel the turn", Kind::Cancel),
        _ if command
            && decision["acceptWithExecpolicyAmendment"]["execpolicy_amendment"].is_array() =>
        {
            return Some(option(
                &format!("command-rule:{index}"),
                "Allow and remember the command rule",
                Kind::Allow,
                result,
            ));
        }
        _ if command => {
            let amendment = &decision["applyNetworkPolicyAmendment"]["network_policy_amendment"];
            let host = amendment["host"].as_str()?;
            let (action, kind) = match amendment["action"].as_str()? {
                "allow" => ("Always allow", Kind::Allow),
                "deny" => ("Always deny", Kind::Deny),
                _ => return None,
            };
            return Some(option(
                &format!("network-rule:{index}"),
                &format!("{action} {host}"),
                kind,
                result,
            ));
        }
        _ => return None,
    };
    Some(option(id, label, kind, result))
}

fn option(id: &str, label: &str, kind: Kind, result: Value) -> (ApprovalOption, Value) {
    (
        ApprovalOption {
            id: id.into(),
            label: label.into(),
            kind,
        },
        result,
    )
}
