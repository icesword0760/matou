use super::*;
use crate::protocol::{ApprovalPolicy, CodexProfile, OperationOutcome, PermissionFact};

pub(super) fn profiles(reply: &Value) -> Vec<CodexProfile> {
    let Some(data) = reply["data"].as_array() else {
        return Vec::new();
    };
    let mut list: Vec<CodexProfile> = data
        .iter()
        .filter_map(|entry| {
            let profile = CodexProfile::from_id(entry["id"].as_str()?)?;
            (entry["allowed"] == true
                && data
                    .iter()
                    .filter(|other| other["id"] == entry["id"])
                    .count()
                    == 1)
                .then_some(profile)
        })
        .collect();
    if list.contains(&CodexProfile::Unrestricted) && !list.contains(&CodexProfile::FullAccess) {
        list.push(CodexProfile::FullAccess);
    }
    list
}

// Entering alone isn't enough. The same connection must offer a way back
// without imposing a different model. Keep the user's current effort.
pub(super) fn has_plan_presets(reply: &Value) -> bool {
    let Some(modes) = reply["data"].as_array() else { return false };
    ["plan", "default"].into_iter().all(|kind| {
        let mut matches = modes.iter().filter(|preset| preset["mode"] == kind);
        matches.next().is_some_and(|preset| preset.get("model") == Some(&Value::Null))
            && matches.next().is_none()
    })
}

#[derive(Default)]
pub(super) struct Exchange {
    // The display fact intentionally omits native read restrictions.
    baseline: Option<Value>,
    receipt: Option<(String, String, CheckedAction)>,
}

impl Exchange {
    pub(super) fn start(reply: &Value, supported: bool) -> Self {
        let sandbox = &reply["sandbox"];
        let fact = super::super::settings::permission_fact(reply, "sandbox");
        let read_only = sandbox["networkAccess"] == false
            && crate::conversation::restore::codex_read_scope(sandbox).is_some()
            && fact
                .and_then(|p| p.plan_change(ProviderId::Codex))
                .is_some();
        let preset = fact
            .and_then(PermissionFact::codex_profile)
            .is_some_and(|p| {
                let active = &reply["activePermissionProfile"];
                *sandbox == p.policy()
                    && (active.is_null()
                        || active["id"] == p.cli_profile_id() && active["extends"].is_null())
            });
        let eligible = supported
            && (read_only || preset)
            && reply["thread"]["modelProvider"] == reply["modelProvider"]
            && reply["thread"]["cwd"] == reply["cwd"]
            && ["cwd", "model", "modelProvider"].iter().all(|k| {
                reply[*k].as_str().is_some_and(|s| !s.trim().is_empty())
            })
            && reply.get("reasoningEffort").is_some_and(|e| e.is_null() || e.as_str().is_some_and(|s| !s.is_empty()));
        Self {
            baseline: eligible.then(|| json!({
                "sandboxPolicy": sandbox, "approvalsReviewer": "user", "cwd": reply["cwd"],
                "modelProvider": reply["modelProvider"], "model": reply["model"],
                "effort": reply["reasoningEffort"], "approvalPolicy": reply["approvalPolicy"],
            })),
            receipt: None,
        }
    }

    pub(super) fn available(&self) -> bool { self.baseline.is_some() }

    pub(super) fn unchanged(&self) -> Option<Self> {
        Some(Self {
            baseline: Some(self.baseline.clone()?),
            receipt: None,
        })
    }

    // A model write also emits a complete permissions notice. Reuse the
    // existing scope only if that notice changes exactly the requested fields.
    pub(super) fn model_choice(&self, model: &str, effort: &str) -> Option<Self> {
        let mut baseline = self.baseline.clone()?;
        baseline["model"] = json!(model);
        baseline["effort"] = json!(effort);
        Some(Self { baseline: Some(baseline), receipt: None })
    }

    pub(super) fn confirms(&self, id: &str, notice: &Value) -> bool {
        notice["threadId"] == id && self.baseline.as_ref().and_then(Value::as_object)
            .is_some_and(|fields| fields.iter().all(|(k, v)| notice["threadSettings"].get(k) == Some(v)))
    }
}

impl CodexAdapter {
    pub(super) fn controls_available(&self) -> bool {
        self.account_check.is_none()
            && self.approval.available()
            && (self.managed.is_some() || self.owned_stdio && !self.profiles.is_empty())
    }

    pub(super) fn profile_eligible(&self) -> bool {
        self.controls_available()
            && self
                .permission
                .and_then(PermissionFact::codex_profile)
                .is_some_and(|p| {
                    self.approval
                        .baseline
                        .as_ref()
                        .is_some_and(|b| b["sandboxPolicy"] == p.policy())
                })
    }

    pub(super) fn change_policy(
        &mut self, op: &CheckedOperation, live: &EventMeta,
    ) -> Result<DispatchAck, AdapterError> {
        let unsupported = || AdapterError::unsupported("Codex session settings");
        let from = self.permission_fact().ok_or_else(unsupported)?;
        if !self.controls_available()
            || op.source() != self.material_scope() || self.shutdown_signal.requested()
            || self.skill_lease.is_some() || self.terminal_error.is_some()
        { return Err(unsupported()); }
        let mut expected = self.approval.baseline.clone().ok_or_else(unsupported)?;
        let mut after = from;
        let PermissionFact::Codex { approval, plan, .. } = &mut after else { return Err(unsupported()) };
        let mut params = json!({"threadId":live.session_id});
        match op.action() {
            CheckedAction::CodexProfile {
                from: original,
                target,
            } if *original == from
                && from.codex_profile() != Some(*target)
                && self.codex_profiles().contains(target) =>
            {
                params["permissions"] = json!(target.cli_profile_id());
                params["approvalPolicy"] = json!(target.approval());
                expected["sandboxPolicy"] = target.policy();
                expected["approvalPolicy"] = json!(target.approval());
                let mut desired =
                    super::super::settings::permission_fact(&expected, "sandboxPolicy")
                        .ok_or_else(unsupported)?;
                if let PermissionFact::Codex { plan: preserve, .. } = &mut desired {
                    *preserve = *plan;
                }
                after = desired;
            }
            CheckedAction::Permission { from: original } if *original == from => {
                let (source, target) = from.plan_change(ProviderId::Codex).ok_or_else(unsupported)?;
                if expected["approvalPolicy"] != source { return Err(unsupported()); }
                *approval = if target == "untrusted" { ApprovalPolicy::Untrusted } else { ApprovalPolicy::OnRequest };
                expected["approvalPolicy"] = json!(target);
                params["approvalPolicy"] = json!(target);
            }
            CheckedAction::SessionPlan { active } if *active == *plan && self.codex_plan_change() => {
                *plan = !*active;
                params["collaborationMode"] = json!({
                    "mode": if *plan { "plan" } else { "default" },
                    "settings": { "model":expected["model"], "reasoning_effort":expected["effort"],
                        "developer_instructions":null }
                });
            }
            _ => return Err(unsupported()),
        }
        let mode = params.get("collaborationMode").cloned();
        let requested_profile = params.get("permissions").cloned();
        self.approval = Exchange::default();
        self.permission = None;
        let revision = self.settings.grant_revision;
        let account = self.settings.account_revision;
        let turns = self.stream.turns_started;
        let id = self.request("thread/settings/update", params)?;
        let unknown = || failure(DELIVERY_UNKNOWN, "Codex settings were not verified", false);
        let deadline = Instant::now() + self.control_timeout;
        let (mut ack, mut notice) = (false, false);
        // The notification has no RPC id. Fence it between the pre-write drain
        // and the matching reply + one complete, same-thread settings change.
        while !ack || !notice {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err(unknown()); }
            let Some(frame) = self.read(self.shutdown_signal.wait_slice(remaining)?)? else { continue };
            match &frame {
                CodexInbound::Response { id: got, result, error } if got == &id => {
                    if ack || error.is_some() || result.as_ref() != Some(&json!({})) { return Err(unknown()); }
                    ack = true;
                    continue;
                }
                CodexInbound::Notification { method, params } if method == "thread/settings/updated" => {
                    let observed = &params["threadSettings"]["collaborationMode"];
                    if notice || params["threadId"] != live.session_id
                        || !expected.as_object().unwrap().iter().all(|(k, v)| params["threadSettings"].get(k) == Some(v))
                        || requested_profile.as_ref().is_some_and(|wanted| {
                            let active = &params["threadSettings"]["activePermissionProfile"];
                            active["id"] != *wanted
                                || !active["extends"].is_null()
                                || observed["mode"]
                                    != if from.planning() == Some(true) {
                                        "plan"
                                    } else {
                                        "default"
                                    }
                        })
                        || mode.as_ref().is_some_and(|wanted| {
                            observed["mode"] != wanted["mode"]
                                || observed["settings"]["model"] != expected["model"]
                                || observed["settings"].get("reasoning_effort") != expected.get("effort")
                        })
                    { return Err(unknown()); }
                    notice = true;
                }
                _ => {}
            }
            self.route(frame)?;
        }
        if !self.drain_available()? || self.settings.account_revision != account
            || self.settings.grant_revision != revision + 1 || self.requests.has_pending()
            || self.stream.turns_started != turns || self.stream.root.is_some()
            || self.shutdown_signal.requested() || self.terminal_error.is_some()
            || self.permission_fact() != Some(after)
        { return Err(unknown()); }
        // Never reapply an earlier launch preset on the next turn.
        self.permissions = PermissionSettings::default();
        if let Some(facts) = &mut self.facts {
            facts.permission = self.permission;
            if let CheckedAction::CodexProfile { target, .. } = op.action() {
                facts.network = target.network();
                facts.read_scope = target.read_scope();
            }
        }
        self.approval = Exchange {
            baseline: Some(expected),
            receipt: Some((op.op_id().into(), op.source().into(), op.action().clone())),
        };
        let RequestId::Number(id) = id else { return Err(unknown()) };
        Ok(op.ack(true, Some(id.to_string())))
    }

    pub(super) fn policy_result(&self, op: &CheckedOperation) -> OperationOutcome {
        if let Some((id, source, action)) = &self.approval.receipt
            && id == op.op_id() && source == op.source() && action == op.action()
            && self.live_meta().is_some_and(|m| op.check_connection(&m).is_ok())
        { OperationOutcome::Applied } else { OperationOutcome::Unknown }
    }
}
