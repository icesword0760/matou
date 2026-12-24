//! A readback belongs to the one SDK root opened for this card. The host
//! checks it again at execution; an unextended SDK has no command grants.
use super::*;
use crate::protocol::GoalUsage;
use crate::{
    conversation::{CheckedAction, restore::{RestoreFacts, Source}},
    protocol::{CommandSource, DiscoveredCommand, Discovery, GoalChoice, GoalPhase, GoalView, ModelOptions, OperationOutcome, PermissionFact},
};
use std::{path::PathBuf, sync::Arc};

fn goal_view(value: &Value) -> Option<GoalView> {
    let view: GoalView = serde_json::from_value(value.clone()).ok()?;
    Uuid::parse_str(&view.ticket).ok()?;
    let GoalUsage::Rounds { rounds, limit } = view.usage else { return None };
    if matches!(view.phase, GoalPhase::UsageLimited | GoalPhase::BudgetLimited) { return None; }
    let valid = if view.phase == GoalPhase::None {
        view.objective.is_empty() && rounds == 0 && limit == 0
    } else {
        !view.objective.trim().is_empty() && view.objective.len() <= 64 * 1024
            && !view.objective.contains('\0') && limit > 0 && rounds <= limit
    };
    valid.then_some(view)
}

fn recorded(old: &GoalView, next: &GoalView, choice: GoalChoice, objective: &str) -> bool {
    use GoalChoice::*;
    if old.ticket == next.ticket { return false; }
    let GoalUsage::Rounds { rounds, limit } = old.usage else { return false };
    let retained = old.usage == next.usage;
    match choice {
        Start(n) => next.phase == GoalPhase::Active && next.objective == objective
            && next.usage == (GoalUsage::Rounds { rounds: 0, limit: n as u32 }),
        Edit => next.phase == old.phase && next.objective == objective && retained,
        Extend => next.phase == old.phase && next.objective == old.objective
            && limit.checked_add(3).is_some_and(|limit| next.usage == GoalUsage::Rounds { rounds, limit }),
        Read | StartNative | StartTokens(_) | ExtendTokens => false,
        Pause | Resume => retained && next.objective == old.objective
            && next.phase == if choice == Pause { GoalPhase::Paused } else { GoalPhase::Active },
        Clear => next.phase == GoalPhase::None,
    }
}

fn skill_source(source: &CommandSource) -> Option<&'static str> {
    Some(match source {
        CommandSource::Project => "repo",
        CommandSource::Personal => "user",
        CommandSource::Skill => "extension",
        CommandSource::System => "system",
        _ => return None,
    })
}

fn skill_rows(params: &Value) -> Option<Vec<DiscoveredCommand>> {
    use std::collections::HashSet;
    let rows = params["rows"].as_array()?;
    if rows.len() > 4096 { return None; }
    let mut names = HashSet::new();
    let mut tickets = HashSet::new();
    rows.iter().map(|row| {
        let name = row["name"].as_str()?;
        let ticket = row["ticket"].as_str()?;
        if name.len() > 128 || !super::super::skill_name(name) || !names.insert(name)
            || !tickets.insert(Uuid::parse_str(ticket).ok()?) { return None; }
        let source = match row["source"].as_str()? {
            "repo" => CommandSource::Project,
            "user" => CommandSource::Personal,
            "extension" => CommandSource::Skill,
            "system" => CommandSource::System,
            _ => return None,
        };
        Some(DiscoveredCommand { name: name.into(), source, skill_ticket: Some(ticket.into()) })
    }).collect()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Controls {
    session_id: String,
    cwd: PathBuf,
    created: u64,
    provider: String,
    pub(super) model: String,
    effort: Option<String>,
    pub(super) scope: String,
    pub(super) images: bool,
    pub(super) official: bool,
    credential_source: Option<String>,
    permission: Option<String>,
    plan: Option<bool>,
    commands: Vec<String>,
    feedback: Option<crate::protocol::FeedbackPreview>,
    archive: Option<u64>,
    models: Vec<String>,
    efforts: Vec<String>,
    #[serde(skip)]
    pub(super) discovery: Option<Arc<Discovery>>,
    #[serde(skip)]
    goal: Option<GoalView>,
}

impl Controls {
    pub(super) fn has(&self, name: &str) -> bool {
        self.commands.iter().any(|v| v == name)
    }
    fn skills(&self) -> impl Iterator<Item=&DiscoveredCommand> {
        let all = match self.discovery.as_deref() {
            Some(Discovery::Ready(items)) => items.as_slice(),
            _ => &[],
        };
        all.iter().filter(|item| item.skill_ticket.is_some())
    }
    fn commands(&self, skills: impl IntoIterator<Item=DiscoveredCommand>) -> Discovery {
        let mut rows = Vec::new();
        if let Some(offset) = self.archive {
            rows.push(DiscoveredCommand {
                name: "export".into(), source: CommandSource::DshArchive { offset }, skill_ticket: None,
            });
        }
        if self.official && self.has("plan") && self.permission().is_some()
            && let Some(active) = self.plan
        {
            rows.push(DiscoveredCommand {
                name: "plan".into(), source: CommandSource::DshPlan { active }, skill_ticket: None,
            });
        }
        if self.official && self.permission().is_some() {
            if self.has("feedback") && let Some(preview) = self.feedback {
                rows.push(DiscoveredCommand {
                    name: "feedback".into(), source: CommandSource::DshFeedback(preview), skill_ticket: None,
                });
            }
            if self.has("goal") && let Some(view) = &self.goal {
                rows.push(DiscoveredCommand {
                    name: "goal".into(), source: CommandSource::DshGoal(view.clone()), skill_ticket: None,
                });
            }
            rows.extend(skills.into_iter().filter(|item| !self.has(&item.name)));
        }
        Discovery::Ready(rows)
    }
    pub(super) fn advance_history(&mut self, seq: u64) {
        if seq != 0 && (self.archive.is_some_and(|offset| seq >= offset)
            || self.feedback.is_some_and(|preview| seq >= preview.offset))
        {
            let end = seq.saturating_add(1);
            if let Some(preview) = &mut self.feedback { preview.offset = end; }
            if self.archive.is_some() { self.archive = Some(end); }
            self.discovery = Some(Arc::new(self.commands(self.skills().cloned())));
        }
    }
    pub(super) fn permission(&self) -> Option<PermissionFact> {
        let (workspace_write, full_access) = match self.permission.as_deref()? {
            "read-only" => (false, false),
            "workspace-write" => (true, false),
            "danger-full-access" => (true, true),
            _ => return None,
        };
        Some(PermissionFact::Dsh {
            workspace_write,
            full_access,
            plan: self.plan?,
        })
    }
    pub(super) fn options(&self, option: &str) -> Option<ModelOptions> {
        let (current, values) = match option {
            "model" => (&self.model, &self.models),
            "effort" => (self.effort.as_ref()?, &self.efforts),
            _ => return None,
        };
        if !values.contains(current) { return None; }
        Some(ModelOptions {
            option: option.into(), current: current.clone(),
            source: self.scope.clone(), values: values.clone(),
        })
    }
    pub(super) fn facts(&self) -> RestoreFacts {
        RestoreFacts {
            confirmed: true, cwd: Some(self.cwd.clone()), source: Source::Reply,
            dsh_created: Some(self.created),
            route: self.official.then(|| self.provider.clone()),
            token_source: self.official.then(|| {
                self.credential_source
                    .clone()
                    .unwrap_or_else(|| "env".into())
            }),
            permission: self.permission(),
            ..RestoreFacts::launch(ProviderId::Dsh, self.session_id.clone(),
                Some(self.model.clone()), self.effort.clone())
        }
    }
}

impl DshAdapter {
    pub(super) fn live_controls(&self) -> Option<&Controls> {
        self.controls.as_ref().filter(|s| {
            self.process.is_some() && self.terminal_error.is_none()
                && self.generation == Some(self.spec.generation)
                && self.session_id.as_ref() == Some(&s.session_id)
                && !self.shutdown_signal.requested()
        })
    }
    pub(super) fn read_controls(&self, id: &str, value: Value) -> Result<Controls, AdapterError> {
        let denied = || failure("capabilities_changed", "DSH session readback failed", false);
        let mut state: Controls = serde_json::from_value(value).map_err(|_| denied())?;
        let safe = |s: &String| !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control);
        if state.session_id != id || state.provider != self.launch.provider
            || state.created == 0 || Uuid::parse_str(&state.scope).is_err()
            || self.controls.as_ref().is_some_and(|s| s.created != state.created)
            || !crate::conversation::restore::directory_matches(&self.spec.cwd, &state.cwd)
            || !safe(&state.model) || state.models.len() > 256 || state.efforts.len() > 32
            || !state.models.iter().chain(&state.efforts).all(safe)
        {
            return Err(denied());
        }
        state.official &= match state.credential_source.as_deref() {
            Some("file") => super::super::handoff::profile_revision(&self.launch.env).is_some(),
            Some("managed") => {
                crate::conversation::restore::is_managed_dsh_provider(&self.launch.provider)
                    && matou_native_core::pty::get_var(&self.launch.env, "MATOU_DSH_ROUTE_KEY")
                        .is_some_and(|v| !v.is_empty())
            }
            Some("env") | None => {
                matou_native_core::pty::get_var(&self.launch.env, "DEEPSEEK_API_KEY")
                    .is_some_and(|v| !v.is_empty())
            }
            _ => false,
        };
        state.images &= state.official && state.models.contains(&state.model);
        let old = self.controls.as_ref();
        if state.official && state.has("goal") && state.permission().is_some() {
            state.goal = old.and_then(|c| c.goal.clone());
        }
        state.discovery = old.filter(|old| old.scope == state.scope && old.official == state.official
                && old.feedback == state.feedback && old.archive == state.archive)
            .and_then(|old| old.discovery.clone()).or_else(|| {
                Some(Arc::new(state.commands(old.into_iter().flat_map(Controls::skills).cloned())))
            });
        Ok(state)
    }
    pub(super) fn update_skills(&mut self, params: Value) {
        let Some(state) = self.controls.as_mut() else { return };
        if params["sessionId"] != state.session_id || params["created"] != state.created { return; }
        let next = state.commands(skill_rows(&params).unwrap_or_default());
        if state.discovery.as_deref() != Some(&next) {
            state.discovery = Some(Arc::new(next));
        }
    }
    pub(super) fn update_goal(&mut self, params: Value) {
        let Some(state) = self.controls.as_mut() else { return };
        if params["sessionId"] != state.session_id || params["created"] != state.created
            || !state.official || !state.has("goal") || state.permission().is_none() { return; }
        let next = goal_view(&params["goal"]);
        if state.goal != next {
            state.goal = next;
            state.discovery = Some(Arc::new(state.commands(state.skills().cloned())));
        }
    }
    pub(super) fn open_controls(&mut self, id: &str, resume: bool) -> Result<(), AdapterError> {
        let mut params = json!({"sessionId":id});
        if resume {
            params["created"] = json!(self.launch.expected_created
                .ok_or_else(|| failure("identity_missing", "Missing saved DSH identity", false))?);
        }
        let value = self.rpc("matou/open", params, self.startup_timeout, "open_timeout")?;
        let state = self.read_controls(id, value)?;
        if resume && (!state.official || Some(state.created) != self.launch.expected_created) {
            return Err(failure("identity_mismatch", "DSH returned a different session", false));
        }
        if !resume && state.model != self.launch.model {
            return Err(failure("model_mismatch", "DSH opened a different model", false));
        }
        self.launch.expected_created = Some(state.created);
        self.controls = Some(state);
        Ok(())
    }
    pub(super) fn refresh_controls(&mut self) -> Result<(), AdapterError> {
        let Some(id) = self.session_id.clone().filter(|_| self.controls.is_some()
            && self.pending.is_empty() && self.active_turn.is_none()) else { return Ok(()) };
        let result = self.rpc("matou/status", json!({"sessionId":id}), self.control_timeout, "status_timeout")
            .and_then(|v| self.read_controls(&id, v));
        match result {
            Ok(state) => { self.controls = Some(state); Ok(()) }
            Err(e) => { self.controls = None; Err(e) }
        }
    }
    pub(super) fn stop_turn(
        &mut self, live: &EventMeta, op: &CheckedOperation, turn: &str,
    ) -> Result<DispatchAck, AdapterError> {
        let denied = || AdapterError::unsupported("DSH turn changed");
        let unconfirmed = || failure("stop_unconfirmed", "DSH turn end unconfirmed", true);
        let state = self.live_controls().ok_or_else(denied)?;
        let number = turn.parse::<u64>().ok().filter(|n| *n > 0 && n.to_string() == turn).ok_or_else(denied)?;
        if op.source() != "turn" || self.active_turn.as_deref() != Some(turn) || !self.pending.is_empty() {
            return Err(denied());
        }
        let params = json!({"sessionId": live.session_id, "scope": state.scope, "id": op.op_id(),
            "option": "stop", "turn": number});
        let deadline = Instant::now() + self.control_timeout;
        let before = self.events.len();
        let reply = self.rpc("matou/operate", params, self.control_timeout, "stop_unconfirmed")?;
        if reply["id"] != op.op_id() || reply["turn"] != number || reply["status"] != "accepted" {
            return Err(unconfirmed());
        }
        // Preserve the SDK process and every event for the next poll. The
        // RPC receipt alone doesn't say whether the requested turn stopped.
        while self.active_turn.as_deref() == Some(turn) {
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() || !self.pending.is_empty() {
                return Err(unconfirmed());
            }
            if let Some(frame) = self.read(self.shutdown_signal.wait_slice(wait)?)? {
                self.route_frame(frame)?;
            }
        }
        if !self.events[before..].iter().any(|event| matches!(&event.event,
            ConversationEvent::TurnEnded { turn_id, reason: crate::conversation::TurnEndReason::Interrupted, .. }
                if turn_id == turn))
        {
            return Err(unconfirmed());
        }
        Ok(op.ack(true, Some(turn.to_owned())))
    }

    pub(super) fn apply_control(
        &mut self, live: &EventMeta, op: &CheckedOperation,
    ) -> Result<DispatchAck, AdapterError> {
        let denied = || AdapterError::unsupported("DSH session control not available");
        let state = self.live_controls().ok_or_else(denied)?;
        if (self.active_turn.is_some() && !op.pauses_goal()) || !self.pending.is_empty()
            || self.control_result.as_ref().is_some_and(|(id, _)| id == op.op_id())
        {
            return Err(denied());
        }
        let (option, value) = match op.action() {
            CheckedAction::DshArchive { offset, folder } if state.archive == Some(*offset) => {
                op.check_target(live, &state.scope, op.action())?;
                // The user-selected destination never enters the provider.
                let stage = std::env::temp_dir().join(folder);
                if !stage.symlink_metadata().is_ok_and(|m| m.is_dir()) { return Err(denied()); }
                let params = json!({"sessionId":live.session_id, "scope":state.scope,
                    "id":op.op_id(), "option":"archive", "offset":offset, "folder":stage});
                let reply = self.rpc("matou/operate", params, Duration::from_secs(120), "archive_timeout")?;
                let staged = reply["id"] == op.op_id() && reply["status"] == "staged"
                    && stage.join("session.zip").symlink_metadata().is_ok_and(|m| m.is_file() && m.len() > 0);
                let outcome = if staged { OperationOutcome::Applied } else { OperationOutcome::Rejected };
                self.control_result = Some((op.op_id().into(), outcome));
                return Ok(op.ack(staged, None));
            }
            CheckedAction::SessionGoal { choice, objective } => {
                let current = state.goal.clone().filter(|g| g.allows(*choice)).ok_or_else(denied)?;
                op.check_target(live, &current.ticket, op.action())?;
                let (action, rounds) = match choice {
                    GoalChoice::Start(n) => ("start", *n),
                    GoalChoice::Read
                    | GoalChoice::StartNative
                    | GoalChoice::StartTokens(_)
                    | GoalChoice::ExtendTokens => return Err(denied()),
                    GoalChoice::Edit => ("edit", 0),
                    GoalChoice::Pause => ("pause", 0),
                    GoalChoice::Resume => ("resume", 0),
                    GoalChoice::Extend => ("extend", 0),
                    GoalChoice::Clear => ("clear", 0),
                };
                let params = json!({"sessionId":live.session_id, "scope":state.scope,
                    "id":op.op_id(), "option":"goal", "ticket":current.ticket,
                    "action":action, "objective":objective, "rounds":rounds});
                let reply = self.rpc("matou/operate", params, self.control_timeout, "goal_timeout")?;
                let outcome = if reply["id"] != op.op_id() { OperationOutcome::Unknown }
                    else if reply["status"] == "rejected" { OperationOutcome::Rejected }
                    else if reply["status"] == "applied" && let Some(next) = goal_view(&reply["goal"]) {
                        if recorded(&current, &next, *choice, objective) { OperationOutcome::Applied }
                        else { OperationOutcome::Mismatch }
                    } else { OperationOutcome::Unknown };
                self.control_result = Some((op.op_id().into(), outcome));
                return Ok(op.ack(true, Some(op.op_id().into())));
            }
            CheckedAction::Skill { name, version, text } => {
                let item = state.skills().find(|i| i.name == *name && i.skill_ticket.as_ref() == Some(version))
                    .ok_or_else(denied)?;
                op.check_target(live, skill_source(&item.source).ok_or_else(denied)?, op.action())?;
                let params = json!({"sessionId":live.session_id, "scope":state.scope,
                    "id":op.op_id(), "option":"skill", "name":name, "ticket":version, "text":text});
                let reply = self.rpc("matou/operate", params, Duration::from_secs(12), "skill_timeout")?;
                if reply["id"] == op.op_id() {
                    if reply["status"] == "rejected" { return Ok(op.ack(false, None)); }
                    if reply["status"] == "accepted"
                        && let Some(message) = reply["messageId"].as_str().filter(|s| !s.trim().is_empty())
                    {
                        return Ok(op.ack(true, Some(message.to_owned())));
                    }
                }
                return Err(failure("delivery_unknown", "DSH skill receipt missing", false));
            }
            CheckedAction::DshSetting { option, value } => {
                let options = state.options(option).ok_or_else(denied)?;
                if options.current == *value || !options.values.contains(value) { return Err(denied()); }
                (option.as_str(), value.as_str())
            }
            CheckedAction::Permission { from } if state.has("permission")
                && state.permission() == Some(*from) => {
                ("permission", from.plan_change(ProviderId::Dsh).ok_or_else(denied)?.1)
            }
            CheckedAction::PermissionTarget { from, target } if state.has("permission")
                && state.permission() == Some(*from)
                && from.permission_mode_id(ProviderId::Dsh)
                    .is_some_and(|source| from.allows_permission_transition(ProviderId::Dsh, source, target)) => {
                ("permission", target.as_str())
            }
            CheckedAction::DshCompact if state.has("compact") => ("compact", ""),
            CheckedAction::DshFeedback { preview, note } if state.has("feedback") && state.official
                && state.permission().is_some() && state.feedback == Some(*preview) => ("feedback", note.text.as_str()),
            CheckedAction::SessionPlan { active } if state.has("plan") && state.official
                && state.plan == Some(*active) && state.permission().is_some() =>
                ("plan", if *active { "plan-off" } else { "plan-on" }),
            CheckedAction::DshPlanTask { .. } if state.has("plan") && state.official
                && state.plan == Some(false) && state.permission().is_some() => ("plan", "plan-on"),
            _ => return Err(denied()),
        };
        op.check_target(live, &state.scope, op.action())?;
        let mut params = json!({"sessionId":live.session_id, "scope":state.scope,
            "id":op.op_id(), "option":option, "value":value});
        if let CheckedAction::DshFeedback { preview, note } = op.action() {
            params["feedback"] = json!(preview);
            if let Some(category) = note.category { params["category"] = json!(category); }
        }
        let task = matches!(op.action(), CheckedAction::DshPlanTask { .. });
        let deadline = match op.action() {
            CheckedAction::DshPlanTask { task } => {
                params["task"] = json!(task);
                Duration::from_secs(12)
            }
            CheckedAction::DshCompact => Duration::from_secs(120),
            _ => self.control_timeout,
        };
        let result = self.rpc("matou/operate", params, deadline, "control_timeout");
        let reply = match result {
            Ok(r) if r["id"] == op.op_id() => r,
            other => {
                if self.refresh_controls().is_err() { self.controls = None; }
                return Err(other.err().unwrap_or_else(|| failure("control_unknown", "DSH reply mismatch", false)));
            }
        };
        let next = self.read_controls(&live.session_id, reply["state"].clone())
            .inspect_err(|_| self.controls = None)?;
        use OperationOutcome::*;
        let outcome = match reply["status"].as_str() {
            Some("rejected") if option == "feedback" => Rejected,
            Some("recorded") if option == "feedback" => Applied,
            _ if option == "feedback" => Unknown,
            Some("empty") if option == "compact" => NoHistory,
            Some("applied") if option == "compact" => Applied,
            _ if task && reply["messageId"].as_str().is_none_or(|s| s.trim().is_empty()) => Unknown,
            Some("applied") if option == "permission" =>
                if next.permission.as_deref() == Some(value)
                    && next.plan == self.controls.as_ref().and_then(|old| old.plan) { Applied } else { Mismatch },
            Some("applied") if option == "plan" =>
                if next.plan == Some(value == "plan-on") && next.permission().is_some()
                    && self.controls.as_ref().is_some_and(|old| old.permission == next.permission) { Applied } else { Mismatch },
            Some("applied") => match next.options(option) {
                Some(m) if m.current == value => Applied,
                Some(_) => Mismatch,
                None => Unknown,
            },
            _ => Unknown,
        };
        self.control_result = Some((op.op_id().into(), outcome));
        self.controls = Some(next);
        Ok(op.ack(true, Some(op.op_id().into())))
    }
}
