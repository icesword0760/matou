//! One private runtime child owns one desktop pipe. Each card issues a fresh,
//! opaque scope after Ready. A bind never turns a legacy SubmitDraft into a command.
use super::*;
use crate::protocol::{ModeTransition, SessionFacts, TransitionKind, CodexProfile, ComposerAction, ComposerUpdate, OperationOutcome, Submit};
use ConversationUpdate::Composer;
use conversation::composer::catalog::{Catalog, Scope};

fn verified_settings(facts: &restore::RestoreFacts) -> bool {
    facts.provider == ProviderId::Codex
        && facts.confirmed
        && facts.permission.is_some_and(|permission| {
            permission.codex_profile().is_some_and(|profile| {
                profile.network() == facts.network && profile.read_scope() == facts.read_scope
            }) || (permission.is_codex_yolo()
                && facts.network == CodexProfile::Unrestricted.network()
                && facts.read_scope == CodexProfile::Unrestricted.read_scope())
                || (permission.plan_change(ProviderId::Codex).is_some()
                    && facts.network == Some(false)
                    && facts.read_scope.is_some())
        })
}

// A fresh /new thread has no history or native identity. Keep only a
// verified profile for the same route, work directory and model. Never
// translate an on-request policy into a more permissive launcher preset.
pub(super) fn sibling_settings(card: &ConversationCard) -> Result<Value> {
    let blocked = "正在确认当前会话的模型和权限，请稍后重试。";
    let mut facts = card.gate.current.as_ref().context(blocked)?.facts.clone();
    ensure!(
        !card.composer.permission_locked()
            && card.live_permission(&card.composer.menu) == facts.permission
            && facts
                .permission
                .is_some_and(|p| p.codex_profile().is_some() || p.is_codex_yolo())
            && facts.model.is_some()
            && facts.route.is_some()
            && verified_settings(&facts),
        blocked
    );
    facts.id.clear();
    Ok(json!({"codexStart": facts}))
}

pub(super) fn read_sibling_settings(value: &Value) -> Result<restore::RestoreFacts> {
    let facts: restore::RestoreFacts = serde_json::from_value(value.clone())?;
    ensure!(
        facts.id.is_empty()
            && facts.model.is_some()
            && facts.route.is_some()
            && facts
                .permission
                .is_some_and(|p| p.codex_profile().is_some() || p.is_codex_yolo())
            && verified_settings(&facts),
        "无法沿用新会话的模型和权限。"
    );
    Ok(facts)
}

fn trailing_managed_codex_configs(mut tail: &[&str]) -> usize {
    let original = tail.len();
    while let [head @ .., "-c", value] = tail {
        if value.starts_with("shell_environment_policy.set.MATOU_")
            || value.starts_with("developer_instructions=")
        {
            tail = head;
        } else {
            break;
        }
    }
    original - tail.len()
}

// A verified session policy is not a CLI preset. On recovery never send a
// speculative policy: let the service report it, then compare with the ticket.
pub(super) fn restore_codex_approval(
    args: &mut Vec<std::ffi::OsString>, facts: &restore::RestoreFacts, ticket: &Value,
    sandbox_verified: bool,
) -> Result<()> {
    use crate::protocol::ApprovalPolicy;
    let blocked = restore_gate::PERMISSION_PENDING;
    let target = ticket["target"].as_str();
    let plan_ticket = matches!(target, Some("PlanOn" | "PlanOff"));
    if let Some(profile) = facts.permission.and_then(|p| p.codex_profile())
        && (profile != CodexProfile::ReadOnly
            || target.and_then(CodexProfile::from_id).is_some()
            || sandbox_verified && ticket.is_null() && facts.read_scope == profile.read_scope())
    {
        ensure!(
            verified_settings(facts) && profile.read_scope() == facts.read_scope,
            blocked
        );
        let index = args
            .iter()
            .position(|arg| arg == "--ask-for-approval" || arg == crate::shell_input::CODEX_BYPASS)
            .context(blocked)?;
        let tail: Vec<_> = args[index..]
            .iter()
            .map(|arg| arg.to_str())
            .collect::<Option<_>>()
            .context(blocked)?;
        let managed_tail = trailing_managed_codex_configs(&tail);
        let perm_len = tail.len() - managed_tail;
        let perm_end = index + perm_len;
        ensure!(
            matches!(
                &tail[..perm_len],
                [
                    "--ask-for-approval",
                    "on-request" | "never",
                    "--sandbox",
                    "read-only" | "workspace-write" | "danger-full-access"
                ] | [
                    "--ask-for-approval",
                    "on-request",
                    "-c",
                    _,
                    "-c",
                    _,
                    "-c",
                    "approvals_reviewer=\"user\""
                ] | ["--dangerously-bypass-approvals-and-sandbox"]
            ),
            blocked
        );
        if !ticket.is_null() {
            ensure!(
                ticket["id"].as_str().is_some_and(|id| !id.is_empty()),
                blocked
            );
            if plan_ticket {
                let plan = facts
                    .permission
                    .and_then(|p| p.planning())
                    .context(blocked)?;
                ensure!(
                    ticket["target"] == if plan { "PlanOff" } else { "PlanOn" },
                    blocked
                );
            } else {
                ensure!(
                    target
                        .and_then(CodexProfile::from_id)
                        .is_some_and(|p| p != profile),
                    blocked
                );
                args.splice(index..perm_end, std::iter::empty());
                return Ok(());
            }
        }
        args.splice(
            index..perm_end,
            [
                "--ask-for-approval".into(),
                profile.approval().into(),
                "--sandbox".into(),
                profile.sandbox().into(),
            ],
        );
        return Ok(());
    }
    let (mode, next) = facts.permission.and_then(|p| p.plan_change(ProviderId::Codex)).context(blocked)?;
    ensure!(facts.network == Some(false) && facts.provider == ProviderId::Codex && facts.read_scope.is_some(), blocked);
    let index = args.iter().position(|arg| arg == "--ask-for-approval").context(blocked)?;
    let tail: Vec<_> = args[index + 1..].iter().filter_map(|arg| arg.to_str()).collect();
    ensure!(tail.len() == args.len() - index - 1, blocked);
    let managed_tail = trailing_managed_codex_configs(&tail);
    let perm_len = tail.len() - managed_tail;
    let perm_end = index + 1 + perm_len;
    ensure!(matches!(&tail[..perm_len],
        ["on-request" | "untrusted", "--sandbox", "read-only"]
        | ["on-request", "-c", "sandbox_mode=\"read-only\"", "-c", "default_permissions=\":read-only\"",
           "-c", "approvals_reviewer=\"user\""]), blocked);
    let plan_change = matches!(ticket["target"].as_str(), Some("PlanOn" | "PlanOff"));
    if plan_change {
        let plan = facts.permission.and_then(|p| p.planning()).context(blocked)?;
        ensure!(ticket["target"] == if plan { "PlanOff" } else { "PlanOn" }
            && ticket["id"].as_str().is_some_and(|s| !s.is_empty()), blocked);
    }
    if ticket.is_null() || plan_change {
        args[index + 1] = mode.into();
    } else {
        let target = if next == "untrusted" { ApprovalPolicy::Untrusted } else { ApprovalPolicy::OnRequest };
        ensure!(ticket["target"] == json!(target) && ticket["id"].as_str().is_some_and(|v| !v.is_empty()), blocked);
        // No approval, sandbox or reviewer override may mask the actual reply.
        args.splice(index..perm_end, std::iter::empty());
    }
    Ok(())
}

#[test]
fn codex_permission_recheck_preserves_baseline_without_sending_either_policy() {
    use crate::protocol::{ApprovalPolicy, PermissionFact, Reviewer, SandboxScope};
    let facts = restore::RestoreFacts::codex("id".into(), &json!({"sandbox":{"type":"readOnly","networkAccess":false}}),
        Some(PermissionFact::Codex { plan: false, sandbox: SandboxScope::ReadOnly,
            approval: ApprovalPolicy::OnRequest, reviewer: Reviewer::User }));
    let original = || ["--ask-for-approval", "on-request", "--sandbox", "read-only"]
        .map(std::ffi::OsString::from).to_vec();
    let mut args = original();
    restore_codex_approval(
        &mut args,
        &facts,
        &json!({"id":"ticket","target":"Untrusted"}),
        false,
    )
    .unwrap();
    assert!(args.is_empty());
    assert_eq!(facts.permission.unwrap().plan_change(ProviderId::Codex).unwrap().0, "on-request");
    let mut args = original();
    restore_codex_approval(&mut args, &facts, &Value::Null, false).unwrap();
    assert_eq!(args[1], "on-request");
    args[3] = "workspace-write".into();
    assert!(restore_codex_approval(&mut args, &facts, &Value::Null, false).is_err());
}

#[test]
fn codex_full_access_restore_preserves_trailing_managed_configs() {
    use crate::protocol::{ApprovalPolicy, PermissionFact, Reviewer, SandboxScope};
    let facts = restore::RestoreFacts::codex(
        "id".into(),
        &json!({"sandbox":{"type":"dangerFullAccess"}}),
        Some(PermissionFact::Codex {
            plan: false,
            sandbox: SandboxScope::Unrestricted,
            approval: ApprovalPolicy::Never,
            reviewer: Reviewer::User,
        }),
    );
    let mut args: Vec<std::ffi::OsString> = [
        "-c",
        "check_for_update_on_startup=false",
        "--ask-for-approval",
        "on-request",
        "--sandbox",
        "danger-full-access",
        "-c",
        "shell_environment_policy.set.MATOU_AGENT_STATUS_DIR=\"/tmp/status\"",
        "-c",
        "developer_instructions=\"managed\"",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    restore_codex_approval(&mut args, &facts, &Value::Null, true).unwrap();
    let rendered: Vec<&str> = args.iter().map(|s| s.to_str().unwrap()).collect();
    assert_eq!(
        rendered,
        vec![
            "-c",
            "check_for_update_on_startup=false",
            "--ask-for-approval",
            "never",
            "--sandbox",
            "danger-full-access",
            "-c",
            "shell_environment_policy.set.MATOU_AGENT_STATUS_DIR=\"/tmp/status\"",
            "-c",
            "developer_instructions=\"managed\"",
        ]
    );
    // Non-managed trailing overrides must still be rejected.
    args.extend(["-c".into(), "sandbox_mode=\"read-only\"".into()]);
    assert!(restore_codex_approval(&mut args, &facts, &Value::Null, true).is_err());
}

struct LateMaterial {
    op: Submit,
    items: Vec<Uuid>,
    reply: mpsc::Receiver<OperationOutcome>,
}

#[derive(Default)]
pub(super) struct Session {
    pub(super) facts: SessionFacts,
    transition: ModeTransition,
    inventory:Option<(u64,mpsc::Receiver<Option<Vec<crate::protocol::McpServer>>>)>,
    title_sync:Option<mpsc::Receiver<OperationOutcome>>,
    review:Option<(u64,mpsc::Receiver<Option<crate::protocol::ChangeReport>>)>,
    skill_text:Option<(u64, mpsc::Receiver<Option<String>>)>,
    subscribed: bool,
    pub(super) last_edit: u64,
    pub(super) cleared: Option<draft_edits::SubmittedDraft>,
    pub(super) menus: conversation::composer::slash::Menus,
    discovering: bool,
    discovery_seq: u64,
    pub(super) discovery: Option<Catalog>,
    pub(super) menu: conversation::MenuSnapshot,
    permission: Option<crate::protocol::PermissionFact>,
    codex_approval_change: bool,
    pub(super) permission_binding: Option<(String, u64)>,
    // Independent of draft versions: neither edits nor reconnects settle a write.
    permission_ticket: Option<String>,
    requested: bool,
    refreshing: Option<mpsc::Receiver<()>>,
    diff: Option<(u64, mpsc::Receiver<crate::protocol::GitChanges>)>,
    archive: Option<(u64, mpsc::Receiver<OperationOutcome>)>,
    pub(super) turn: Option<String>,
    advertised: Option<String>,
    material_turn: Option<String>,
    sent_items: Vec<Uuid>,
    late: Option<LateMaterial>,
    stop: Option<(u64, mpsc::Receiver<OperationOutcome>)>,
    pub(super) scope: u64,
    revision: u64,
    enabled: bool,
    materials_enabled: bool,
    bound: Option<Submit>,
    pending: Option<(Submit, mpsc::Receiver<OperationOutcome>)>,
    uncertain: Vec<Submit>,
    last_result: Option<(Submit, OperationOutcome)>,
    last_id: u64,
}

impl Session {
    fn setting(&self, id: &str) -> Option<&crate::protocol::ModelOptions> {
        match id {
            "model-value" => self.menu.model.as_ref(),
            "speed-value" => self
                .menu
                .speed
                .as_ref()
                .filter(|m| m.option == "serviceTier"),
            "effort-value" => self
                .menu
                .reasoning
                .as_ref()
                .filter(|m| m.option == "effort"),
            _ => None,
        }
    }
    pub(super) fn subscribed(&self) -> bool {
        self.subscribed
    }
    pub(super) fn observe(&mut self, envelope: &conversation::EventEnvelope) {
        use conversation::ConversationEvent::*;
        match &envelope.event {
            ApprovalRequested { .. } | QuestionRequested { .. } => self.cancel_binding(),
            Ready => self.turn = None,
            TurnStarted { turn_id } => self.turn = Some(turn_id.clone()),
            TurnEnded { turn_id, .. } | TurnStoppedLocally { turn_id, .. }
                if self.turn.as_ref() == Some(turn_id) =>
            {
                self.turn = None;
                self.material_turn = None;
            }
            _ => {}
        }
    }
    pub(super) fn requires_target(&self, state: EngineState) -> bool {
        self.subscribed
            && matches!(
                state,
                EngineState::Ready {
                    root_running: true,
                    ..
                }
            )
    }
    fn cancel_binding(&mut self) {
        self.bound = None;
        self.transition.cancel_binding();
    }

    pub(super) fn draft_changed(&mut self, draft: &ConversationDraft) {
        if self.transition.invalidate_binding(false, &draft.generation, draft.version) {
            self.bound = None;
        }
    }

    pub(super) fn revoke(&mut self) {
        self.transition.disconnect();
        self.facts = SessionFacts::default();
        self.review=None;
        self.skill_text=None;
        self.cleared = None;
        self.last_edit = 0;
        self.scope = 0;
        self.diff = None;
        self.archive = None;
        self.menus.reset();
        self.discovering = false;
        self.discovery = None;
        // The replacement connection cannot settle a previous pipe's ticket.
        if let Some((op, _)) = self.pending.take() {
            self.uncertain.push(op);
        }
        self.stop = None;
        self.sent_items.clear();
        self.late = None;
        self.material_turn = None;
        self.requested = false;
        self.refreshing = None;
        self.menu = Default::default();
        self.permission = None;
        self.codex_approval_change = false;
        self.enabled = false;
        self.bound = None;
    }
    pub(super) fn can_recheck_permission(&self) -> bool {
        self.permission_locked() && self.pending.is_none()
    }
    pub(super) fn permission_locked(&self) -> bool {
        self.permission_ticket.is_some()
    }
    pub(super) fn busy(&self, draft: &ConversationDraft) -> bool {
        self.stop.is_some() || self.title_sync.is_some()
            || self.pending.as_ref().is_some_and(|(op, _)| !op.changes_policy())
            || self.uncertain.iter().any(|op| {
                op.generation == draft.generation
                    && op.version == draft.version
                    && op.consumes_draft()
            })
    }
}

impl ConversationCard {
    fn composer_ready(&self, running: bool) -> bool {
        self.ready_identity_matches(&self.spec.card_id, None)
            && !self.worker_failed
            && self.identity.as_ref().is_some_and(|id| !id.is_empty())
            && matches!(self.state,EngineState::Ready{root_running,waiting:false,..} if root_running==running)
    }
    fn can_interrupt(&self) -> bool {
        self.worker.supports_interrupt
            || (self.spec.provider == ProviderId::Antigravity
                && self.composer.material_turn.is_some())
    }
    fn active_target(&self) -> Option<String> {
        if !self.composer_ready(true) {
            return None;
        }
        self.composer.turn.clone().filter(|t| !t.is_empty())
    }
    fn compact_available(&self) -> bool {
        self.composer_ready(false) && if matches!(self.spec.provider, ProviderId::Dsh | ProviderId::Claude) {
            self.worker.models.lock().unwrap().compact
        } else {
            self.worker.supports_compact
        }
    }
    pub(super) fn materials_available(&self) -> bool {
        self.worker.supports_materials
            && self.composer_ready(false)
            && self.worker.models.lock().unwrap().material_scope.is_some()
    }

    fn refresh_if_needed(&mut self) {
        if self.composer.subscribed
            && !self.composer.discovering
            && (self.composer_ready(true) || self.composer_ready(false))
        {
            self.composer.discovering = true;
            self.worker.discover(self.worker_generation, false);
        }
        if self.composer.subscribed
            && !self.composer.requested
            && self.composer_ready(false)
            && matches!(self.spec.provider, ProviderId::Claude | ProviderId::Codex | ProviderId::Dsh)
        {
            self.composer.requested = true;
            self.composer.refreshing = Some(self.worker.refresh_models(self.worker_generation));
        }
    }

    fn live_permission(&self, live: &conversation::MenuSnapshot) -> Option<crate::protocol::PermissionFact> {
        let (generation, fact) = live.permission?;
        (generation == self.worker_generation
            && !self.worker_failed
            && matches!(self.state, EngineState::Ready { .. })
            && self.ready_identity_matches(&self.spec.card_id, None)
            && self.identity.as_ref().is_some_and(|id| !id.is_empty()))
            .then_some(fact)
    }

    fn permission_source<'a>(&self, menu: &'a conversation::MenuSnapshot) -> Option<&'a str> {
        if self.spec.provider == ProviderId::Antigravity {
            return menu.permission_source.as_deref();
        }
        let scope = menu.material_scope.as_deref()?;
        if self.spec.provider == ProviderId::Codex {
            let (worker, fact) = menu.permission?;
            if !scope.starts_with("codex-approval:") || self.gate.managed_codex.is_none()
                || worker != self.worker_generation || !self.binding_recorded
                || self.composer.permission_binding.as_ref()?.1 != worker
                || self.gate.current.as_ref()?.facts.permission != Some(fact)
                || !verified_settings(&self.gate.current.as_ref()?.facts)
            { return None; }
        }
        Some(scope)
    }

    fn visible_permission(&self, live: &conversation::MenuSnapshot) -> Option<crate::protocol::PermissionFact> {
        if self.composer.permission_locked() {
            return None;
        }
        let fact = self.live_permission(live)?;
        if self.spec.provider == ProviderId::Antigravity && fact.plan_change(self.spec.provider).is_some() {
            self.permission_source(live)?;
        }
        Some(fact)
    }

    fn review_scope<'a>(&self, live: &'a conversation::MenuSnapshot) -> Option<&'a str> {
        if self.spec.provider != ProviderId::Codex || !self.composer_ready(false)
            || !matches!(self.state, EngineState::Ready { idle: true, background_tasks: 0, .. })
            || self.visible_permission(live).is_none()
        {
            return None;
        }
        self.permission_source(live)
    }

    fn catalog(&mut self, live: conversation::MenuSnapshot, updates: &mut Vec<ConversationUpdate>) {
        let old = &self.composer.menu;
        if old.material_scope.is_some() && old.material_scope != live.material_scope {
            self.controls.invalidate();
            self.materials.revoke();
            if self.materials.occupied() {
                updates.push(Composer(ComposerUpdate::Materials(
                    self.materials.redacted(self.composer.scope, &self.draft),
                )));
            }
        }
        let enabled = self.compact_available();
        let materials = self.worker.supports_materials
            && self.composer_ready(false)
            && live.material_scope.is_some();
        let turn = self.active_target();
        let interrupt = turn.is_some() && self.can_interrupt();
        self.composer.permission = self.visible_permission(&live);
        if let Some(permission) = self.composer.permission {
            self.composer.facts.observe_permission(permission);
        }
        if let Some(goal) = self.live_goal(&live) {
            self.composer.facts.goal = Some(goal);
        }
        let codex_approval_change = self.spec.provider == ProviderId::Codex
            && self.composer.permission.is_some() && self.permission_source(&live).is_some();
        let codex_feedback=if live.feedback_ready && (self.submitted||self.resume_expected.is_some()){self.review_scope(&live).map(str::to_owned)}else{None};
        let review_scope = self.review_scope(&live).map(|scope| if live.review_ready {
            crate::protocol::ReviewAccess::Ready(scope.to_owned())
        } else {
            crate::protocol::ReviewAccess::SandboxUnavailable
        });
        let codex_goal = if codex_approval_change { live.codex_goal.clone() } else { None };
        let codex_plan_change = codex_approval_change && live.codex_plan_change;
        let c = &mut self.composer;
        c.codex_approval_change = codex_approval_change;
        c.advertised = turn.clone();
        c.menu = live;
        if c.scope == 0 {
            c.scope = (Uuid::new_v4().as_u128() as u64).max(1);
        }
        c.enabled = enabled;
        c.materials_enabled = materials;
        c.revision += 1;
        c.cancel_binding();
        let readback = match &c.transition {
            ModeTransition::AwaitingReadback(op) => Some(op.receipt.clone()),
            _ => None,
        };
        updates.push(Composer(ComposerUpdate::Catalog {
            readback,
            plan: c.facts.plan,
            provider: self.spec.provider,
            scope: c.scope,
            revision: c.revision,
            compact: enabled,
            steer: turn.is_some() && self.worker.supports_steer && c.menu.steer,
            interrupt,
            models: c.menu.model.clone(),
            reasoning: c.menu.reasoning.clone(),
            speed: c.menu.speed.clone(),
            permission: c.permission,
            codex_approval_change,
            codex_plan_change,
            codex_profiles: if codex_approval_change {
                c.menu.codex_profiles.clone()
            } else {
                Vec::new()
            },
            review_scope,
            codex_feedback,
            codex_goal,
            references: materials && self.materials.has_references(
                &self.spec.card_id,
                self.identity.as_deref().unwrap_or_default(),
            ),
            files: materials
                && self.materials.files_available(
                    &self.spec.card_id,
                    self.identity.as_deref().unwrap_or_default(),
                ),
            turn,
        }));
        if self.materials.missing() {
            updates.push(Composer(ComposerUpdate::Materials(
                self.materials.redacted(c.scope, &self.draft),
            )));
        }
    }

    pub(super) fn subscribe(&mut self) -> Vec<ConversationUpdate> {
        self.composer.subscribed = true;
        if self.gate.locked() {
            // Subscribe now, publish the catalog only after verified Ready.
            return Vec::new();
        }
        let live = self.worker.models.lock().unwrap().clone();
        self.refresh_explicit(live.model.is_none());
        let mut updates = Vec::new();
        self.catalog(live, &mut updates);
        self.poll_discovery(&mut updates, true);
        if self.outbox.has_saved() {updates.push(self.outbox.update(None));}
        updates
    }

    fn refresh_explicit(&mut self, missing_model: bool) {
        // An explicit open of the composer or its command list retries
        // a first read that raced startup. Never poll for a missing model.
        if missing_model
            && self
                .composer
                .refreshing
                .as_ref()
                .is_none_or(|rx| !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)))
        {
            self.composer.requested = false;
        }
        self.refresh_if_needed();
    }

    // Resolve the same worker announcement at Bind and Submit. A menu label or
    // a name alone is never authority to choose one of several copies.
    fn live_commands(&self) -> Option<&[crate::protocol::DiscoveredCommand]> {
        use crate::protocol::Discovery;
        let c = &self.composer;
        let snapshot = c.discovery.as_ref()?.announcement()?;
        if !self
            .worker
            .discovery
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(generation, live)| {
                *generation == self.worker_generation && Arc::ptr_eq(snapshot, live)
            })
        {
            return None;
        }
        let Discovery::Ready(items) = snapshot.as_ref() else {
            return None;
        };
        Some(items)
    }

    fn plan_target(&self, op: &Submit) -> bool {
        use crate::protocol::CommandSource;
        let Some(plan) = self.composer.permission.and_then(|p| p.planning()) else { return false };
        let key = &op.binding.key;
        if key.version != if plan { "plan-off" } else { "plan-on" }
            || !self.append_offsets.is_empty() || self.materials.occupied()
            || !op.binding.valid_plan_switch(&self.draft.text)
        { return false; }
        if self.spec.provider == ProviderId::Codex {
            return key.source == "codex-plan" && self.composer.menu.codex_plan_change
                && self.composer.codex_approval_change;
        }
        self.spec.provider == ProviderId::Dsh
            && key.source == format!("dsh-plan:{}", self.composer.discovery_seq)
            && self.live_commands().is_some_and(|items| {
                let mut matches = items.iter().filter(|i| i.name == "plan");
                matches.next().is_some_and(|i| i.source == CommandSource::DshPlan { active: plan })
                    && matches.next().is_none()
            })
    }

    fn feedback_target(&self, op: &Submit) -> Option<crate::protocol::FeedbackPreview> {
        use crate::protocol::CommandSource;
        let key = &op.binding.key;
        if self.spec.provider != ProviderId::Dsh
            || key.source != format!("dsh-feedback:{}", self.composer.discovery_seq)
            || !self.append_offsets.is_empty() || !self.history.uncertain.is_empty()
            || !self.composer.uncertain.is_empty() || self.composer.menu.model.is_none()
            || self.composer.menu != *self.worker.models.lock().unwrap() { return None; }
        let mut items = self.live_commands()?.iter().filter(|i| i.name == "feedback");
        let CommandSource::DshFeedback(preview) = items.next()?.source else { return None };
        if items.next().is_some() || key.version != preview.version() { return None; }
        let note = op.feedback.as_ref()?;
        op.binding.feedback_text(&self.draft.text)?;
        (note.valid() && note.include_history == preview.include_history).then_some(preview)
    }

    pub(super) fn live_goal(&self, live: &conversation::MenuSnapshot) -> Option<crate::protocol::GoalView> {
        use crate::protocol::CommandSource;
        if self.spec.provider == ProviderId::Codex {
            return live.codex_goal.clone().filter(|g| g.token_goal());
        }
        let mut goals = self.live_commands()?.iter().filter_map(|item| match &item.source {
            CommandSource::DshGoal(view) if self.spec.provider == ProviderId::Dsh => Some(view),
            CommandSource::NativeGoal(view) if matches!(self.spec.provider, ProviderId::Claude | ProviderId::Antigravity) => Some(view),
            _ => None,
        });
        let view = goals.next()?.clone();
        goals.next().is_none().then_some(view)
    }

    fn goal_target<'a>(&'a self, op: &'a Submit) -> Option<(&'a str, &'a str)> {
        use crate::protocol::{CommandSource, GoalChoice, GoalDecision, GoalInput};
        let key = &op.binding.key;
        let draft_uncertain = !self.append_offsets.is_empty() || !self.history.uncertain.is_empty();
        if !op.controls_goal_readonly()
            && draft_uncertain
            && op.consumes_draft()
            && (op.binding.token.is_some()
                || self
                    .check_text(&self.draft.text, false, &self.append_offsets, &self.history.uncertain)
                    .is_err())
        {
            return None;
        }
        let view = match (self.spec.provider, key.id.as_str()) {
            (ProviderId::Codex, "codex-goal") if key.source == "thread/goal" => {
                let live = self.worker.models.lock().unwrap();
                let view = self.composer.menu.codex_goal.as_ref()?;
                if (!op.controls_goal_readonly() && self.permission_source(&live).is_none()) || live.codex_goal.as_ref() != Some(view)
                    || !view.token_goal() { return None; }
                view
            }
            (ProviderId::Claude | ProviderId::Antigravity, "native-goal")
                if key.source == format!("native-goal:{}", self.composer.discovery_seq)
                    && (op.controls_goal_readonly() || self.composer.permission.is_some()
                        && self.composer.uncertain.is_empty()) =>
            {
                let mut items = self.live_commands()?.iter().filter(|i| i.name == "goal");
                let CommandSource::NativeGoal(view) = &items.next()?.source else { return None };
                if items.next().is_some() || view.usage != (crate::protocol::GoalUsage::Native {can_query:self.spec.provider==ProviderId::Claude}) { return None; }
                view
            }
            (ProviderId::Dsh, "dsh-goal") if key.source == format!("dsh-goal:{}", self.composer.discovery_seq) => {
                let mut items = self.live_commands()?.iter().filter(|i| i.name == "goal");
                let CommandSource::DshGoal(view) = &items.next()?.source else { return None };
                if items.next().is_some() || view.token_goal() { return None; }
                view
            }
            _ => return None,
        };
        if view.ticket != key.version { return None; }
        let input = op.binding.goal_submit_input(&self.draft.text, op.goal.as_ref())?;
        let objective = match op.goal.as_ref()? {
            GoalDecision::Confirm(c) | GoalDecision::NewObjective(c) => input.confirm(view, *c)?,
            GoalDecision::ExtendAndResume(c) if matches!(c, GoalChoice::Extend | GoalChoice::ExtendTokens)
                && input == GoalInput::View => input.confirm(view, *c)?,
            GoalDecision::InlineEdit(body) if input == GoalInput::View && !op.consumes_draft()
                && view.allows(GoalChoice::Edit) && body.len() <= 16 * 1024 && !body.contains('\0')
                && !body.trim().is_empty() && body.trim() != view.objective => body.trim(),
            _ => return None,
        };
        Some((&view.ticket, objective))
    }

    fn skill_target(&self, op: &Submit) -> Option<(&str, &str)> {
        use crate::protocol::CommandSource;
        let c = &self.composer;
        let key = &op.binding.key;
        let items = self.live_commands()?;
        let source = match key.source.as_str() {
            "repo" => CommandSource::Project,
            "user" => CommandSource::Personal,
            "extension" if self.spec.provider == ProviderId::Dsh => CommandSource::Skill,
            "plugin" if self.spec.provider == ProviderId::Claude => CommandSource::Plugin,
            "mcp" if self.spec.provider == ProviderId::Claude => CommandSource::McpPrompt,
            "system" if matches!(self.spec.provider, ProviderId::Dsh | ProviderId::Antigravity) => CommandSource::System,
            _ => return None,
        };
        let (seq, ticket) = key.version.split_once(':')?;
        if seq != c.discovery_seq.to_string() || ticket.is_empty() {
            return None;
        }
        let mut hits = items
            .iter()
            .filter(|e| e.skill_ticket.as_deref() == Some(ticket));
        let item = hits.next()?;
        if hits.next().is_some() || item.source != source {
            return None;
        }
        if source == CommandSource::McpPrompt { crate::protocol::claude_mcp_prompt(&item.name)?; }
        Some((&item.name, item.skill_ticket.as_deref()?))
    }

    fn valid_skill_body(&self, op: &Submit, name: &str) -> bool {
        let b = &op.binding;
        let text = &self.draft.text;
        if text.len() > 64 * 1024 || !self.append_offsets.is_empty() {
            return false;
        }
        let slash = self.spec.provider != ProviderId::Codex;
        if !self.history.uncertain.is_empty() {
            // After restore only a live, explicitly selected skill can account
            // for its own leading slash. Don't clear provenance for later sends.
            let Some(t) = b.token.as_ref() else { return false };
            if !slash || !op.selected_skill_token || self.history.uncertain != [t.start]
                || !self.draft.view.choice.as_deref().is_some_and(|c|
                    c.name == name && c.source == b.key.source && c.token == b.token && !c.use_body)
            {
                return false;
            }
        }
        let mut body = text.clone();
        let end = if let Some(t) = &b.token {
            if text.get(t.clone()).and_then(|s| s.strip_prefix(if slash { '/' } else { '$' })) != Some(name)
                || slash && !text[..t.start].trim().is_empty()
                || text[..t.start]
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_whitespace())
                || text[t.end..]
                    .chars()
                    .next()
                    .is_some_and(|c| !c.is_whitespace())
            {
                return false;
            }
            body.replace_range(t.clone(), "skill");
            t.end
        } else if text.trim().is_empty() {
            return b.consume == (0..0) && b.args == (0..0);
        } else {
            0
        };
        if matches!(b.key.id.as_str(), "claude-skill" | "acp-skill")
            && (text[..end].chars().any(char::is_control)
                || !crate::protocol::valid_slash_skill_args(&text[end..])) { return false; }
        b.consume == (0..text.len())
            && b.args == (text.len() - text[end..].trim_start().len()..text.len())
            && self.check_text(&body, false, &[], &[]).is_ok()
            && !body.split_whitespace().any(|word| {
                if slash {
                    word.strip_prefix('/').is_some_and(conversation::dsh::skill_name)
                } else {
                    conversation::skill_word(word)
                }
            })
    }

    fn valid_plugin_reload(&self, op: &Submit) -> bool {
        let key = &op.binding.key;
        if self.spec.provider != ProviderId::Claude || self.composer.permission.is_none()
            || key.source != format!("claude-plugins:{}", self.composer.discovery_seq)
        { return false; }
        let Some(commands) = self.live_commands() else { return false; };
        let mut hits = commands.iter().filter(|row| row.name == "reload-plugins");
        matches!(hits.next().map(|row| &row.source),
            Some(crate::protocol::CommandSource::ClaudePlugins { ticket })
                if !ticket.is_empty() && key.version == *ticket && hits.next().is_none())
    }

    fn acp_revision(&self, op: &Submit, name: &str) -> Option<u64> {
        use crate::protocol::CommandSource;
        let key = &op.binding.key;
        if self.spec.provider != ProviderId::Antigravity
            || key.source != format!("acp-{name}:{}", self.composer.discovery_seq) { return None; }
        let mut hits = self.live_commands()?.iter().filter(|item| item.name == name);
        let revision = match (name, &hits.next()?.source) {
            ("compact", CommandSource::AntigravityCompact { revision })
            | ("usage", CommandSource::AntigravityUsage { revision })
            | ("plan", CommandSource::AntigravityPlan { revision }) => *revision,
            _ => return None,
        };
        (revision != 0 && hits.next().is_none() && key.version == revision.to_string()).then_some(revision)
    }

    fn valid_compaction(&self, op: &Submit) -> bool {
        use conversation::composer::resolve::{
            Action, Decision, Route, Selection, SlashIntent, SubmitContext, decide,
        };
        let b = &op.binding;
        let provider = self.spec.provider;
        let (source, action) = match provider {
            ProviderId::Claude => ("claude/compact", Action::CompactWithSummary),
            ProviderId::Codex => ("thread/compact/start", Action::Compact),
            ProviderId::Dsh => ("dsh/compact", Action::Compact),
            ProviderId::Antigravity if self.acp_revision(op, "compact").is_some() =>
                (b.key.source.as_str(), Action::CompactThenTask),
            _ => return false,
        };
        if b.key.id != "compact" || b.key.source != source || self.composing {
            return false;
        }
        let text = &self.draft.text;
        // The separate "compact and continue" menu choice requires a
        // confirmed task. A plain menu action never consumes the draft.
        let Some(token) = &b.token else {
            if !b.follow_up { return b.consume == (0..0) && b.args == (0..0); }
            return provider == ProviderId::Antigravity
                && self.append_offsets.is_empty() && self.history.uncertain.is_empty()
                && b.consume == (0..text.len()) && b.args == (text.len() - text.trim_start().len()..text.len())
                && crate::protocol::valid_compact_task(text);
        };
        if !self.append_offsets.is_empty() || !self.history.uncertain.is_empty()
            || token.start != text.len() - text.trim_start().len()
            || text.get(token.clone()) != Some("/compact")
        {
            return false;
        }
        let input = SubmitContext {
            text, provider, composing: false, cross_card: false, has_materials: false,
            selection: Selection::Checked, slash_intent: SlashIntent::Clear,
        };
        match decide(&input, Some(("/compact", action))) {
            Decision::Execute(Route::Compact { summary }, consume) => !b.follow_up
                && b.consume == consume && b.args == (text.len() - summary.map_or(0, str::len)..text.len()),
            Decision::Confirm { task, command } if provider == ProviderId::Antigravity => {
                if b.follow_up {
                    b.consume == (0..text.len()) && b.args == (text.len() - task.len()..text.len())
                        && crate::protocol::valid_compact_task(task)
                } else {
                    b.consume == command && b.args == (0..0)
                }
            }
            _ => false,
        }
    }

    pub(super) fn validates(&self, op: &Submit) -> bool {
        if self.outbox.sending() && !op.controls_goal_readonly() {
            return false;
        }
        let b = &op.binding;
        let k = &b.key;
        let text = &self.draft.text;
        let material = self.materials.occupied();
        if !op.controls_goal_readonly() && (self.composer.permission_locked() || self.composer.uncertain.iter().any(|old| old.blocks_retry(op))) {
            return false;
        }
        if op.changes_policy() && matches!(k.version.as_str(), "plan-on" | "plan")
            && (self.composer.facts.goal_active() || self.live_goal(&self.composer.menu)
                .is_some_and(|goal| goal.phase == crate::protocol::GoalPhase::Active))
        {
            return false;
        }
        if op.feedback.is_some() && !matches!(k.id.as_str(), "dsh-feedback" | "codex-feedback") {
            return false;
        }
        if k.is_goal() {
            let independent = op.controls_goal_readonly();
            return self.composer.subscribed
                && self.ready_identity_matches(&self.spec.card_id, None) && !self.worker_failed
                && self.identity.as_ref().is_some_and(|id| !id.is_empty())
                && (independent || !self.composing && !material
                    && self.composer_ready(false) && self.validate_delivery().is_ok())
                && !b.follow_up
                && (!op.restarts_goal() || !self.composer.facts.plan.active()
                    && self.worker.models.lock().unwrap().permission == self.composer.menu.permission)
                && k.scope == self.composer.scope && k.revision == self.composer.revision
                && (independent && !op.consumes_draft()
                    || op.generation == self.draft.generation && op.version == self.draft.version)
                && op.expected_turn.is_none() && self.goal_target(op).is_some();
        }
        if op.goal.is_some() { return false; }
        if k.id == "compact" && self.spec.provider == ProviderId::Antigravity {
            return !material && self.composer.subscribed && self.composer_ready(false)
                && self.validate_delivery().is_ok() && op.expected_turn.is_none()
                && k.scope == self.composer.scope && k.revision == self.composer.revision
                && op.generation == self.draft.generation && op.version == self.draft.version
                && self.valid_compaction(op);
        }
        if k.id == "codex-feedback" {
            let live = self.worker.models.lock().unwrap().clone();
            return self.spec.provider == ProviderId::Codex
                && !material
                && !self.composing
                && self.composer.subscribed
                && self.composer_ready(false)
                && self.validate_delivery().is_ok()
                && op.expected_turn.is_none()
                && k.scope == self.composer.scope
                && k.revision == self.composer.revision
                && op.generation == self.draft.generation
                && op.version == self.draft.version
                && self.composer.uncertain.is_empty()
                && self.append_offsets.is_empty()
                && self.history.uncertain.is_empty()
                && k.source == "feedback/upload"
                && self.composer.menus.reported("feedback")
                && (self.submitted || self.resume_expected.is_some())
                && live.feedback_ready
                && self.review_scope(&live) == Some(k.version.as_str())
                && op.binding.feedback_text(text).is_some()
                && op.feedback.as_ref().is_some_and(|note| note.valid());
        }
        if k.id == "dsh-feedback" {
            return !material && !self.composing && self.composer.subscribed
                && self.composer_ready(false) && self.validate_delivery().is_ok()
                && k.scope == self.composer.scope && k.revision == self.composer.revision
                && op.generation == self.draft.generation && op.version == self.draft.version
                && op.expected_turn.is_none() && self.feedback_target(op).is_some();
        }
        if matches!(k.id.as_str(), "acp-plan" | "acp-usage" | "claude-plugins") {
            return !self.composing && self.composer.subscribed
                && self.composer_ready(false) && self.validate_delivery().is_ok()
                && k.scope == self.composer.scope && k.revision == self.composer.revision
                && op.generation == self.draft.generation && op.version == self.draft.version
                && op.expected_turn.is_none()
                && self.composer.uncertain.is_empty()
                && if k.id == "acp-plan" {
                    !material && self.append_offsets.is_empty() && self.history.uncertain.is_empty()
                        && b.antigravity_plan_task(text).is_some() && self.acp_revision(op, "plan").is_some()
                } else {
                    // Menu controls neither submit nor consume any part of the
                    // restored draft. Keep its slash provenance for the next send.
                    (b.token.is_none() || !material && self.append_offsets.is_empty() && self.history.uncertain.is_empty())
                        && b.valid_standalone(text) && if k.id == "claude-plugins" {
                            self.valid_plugin_reload(op)
                        } else {
                            self.acp_revision(op, "usage").is_some()
                        }
                };
        }
        if k.id == "codex-review" {
            let live = self.worker.models.lock().unwrap().clone();
            return !material && !self.composing && self.composer.subscribed
                && k.scope == self.composer.scope && k.revision == self.composer.revision
                && op.generation == self.draft.generation && op.version == self.draft.version
                && self.validate_delivery().is_ok() && op.expected_turn.is_none()
                && live.review_ready && self.review_scope(&live) == Some(k.version.as_str())
                && (b.token.is_none() || self.append_offsets.is_empty() && self.history.uncertain.is_empty())
                && b.review_target(text).is_some();
        }
        if matches!(k.id.as_str(), "codex-skill" | "dsh-skill" | "claude-skill" | "acp-skill") {
            return matches!((self.spec.provider, k.id.as_str()),
                   (ProviderId::Codex, "codex-skill") | (ProviderId::Dsh, "dsh-skill")
                   | (ProviderId::Claude, "claude-skill") | (ProviderId::Antigravity, "acp-skill"))
                && !material && self.composer.subscribed
                && self.composer_ready(false) && self.validate_delivery().is_ok()
                && k.scope == self.composer.scope && k.revision == self.composer.revision
                && op.generation == self.draft.generation && op.version == self.draft.version
                && op.expected_turn.is_none() && !b.follow_up
                && self.skill_target(op).is_some_and(|(name, _)| self.valid_skill_body(op, name));
        }
        if matches!(k.id.as_str(), "model-value" | "effort-value" | "speed-value") || op.changes_policy() {
            let c = &self.composer;
            return c.subscribed
                && c.scope == k.scope
                && c.revision == k.revision
                && (!b.follow_up || op.changes_policy())
                && (if k.id == "session-plan" { self.plan_target(op) }
                    else { b.consume == (0..0) && b.token.is_none() && b.args == (0..0) })
                && op.expected_turn.is_none()
                && (op.is_session_switch() || op.generation == self.draft.generation
                    && op.version == self.draft.version)
                && self.validate_delivery().is_ok()
                && !k.version.is_empty()
                && self.ready_identity_matches(&self.spec.card_id, None)
                && self.identity.is_some()
                && !self.worker_failed
                && matches!(
                    self.state,
                    EngineState::Ready {
                        waiting: false,
                        root_running: false,
                        ..
                    }
                )
                && (if op.changes_policy() {
                    matches!(self.state, EngineState::Ready { idle: true, background_tasks: 0, .. })
                        && c.uncertain.is_empty()
                        && (op.is_session_switch() || self.history.uncertain.is_empty())
                        && self.permission_source(&c.menu).is_some()
                        && c.permission == self.live_permission(&c.menu)
                        && c.permission.and_then(|fact| fact.policy_change(self.spec.provider,
                            &k.id, &k.source, &k.version, c.facts.plan.prior_permission()))
                            .is_some_and(|change| !change.requires_confirmation() || op.policy_confirmed())
                        && (k.id == "session-plan"
                            || c.permission.is_some_and(|p| {
                                p.allows_permission_transition(
                                    self.spec.provider,
                                    k.source.as_str(),
                                    k.version.as_str(),
                                )
                            })
                            || self.spec.provider == ProviderId::Codex
                                && c.permission.and_then(|p| p.codex_profile()).is_some_and(
                                    |from| {
                                        from.id() == k.source
                                            && CodexProfile::from_id(&k.version).is_some_and(|to| {
                                                from != to && c.menu.codex_profiles.contains(&to)
                                            })
                                    },
                                ))
                } else {
                    c.setting(&k.id).is_some_and(|m| {
                        m.source == k.source && m.values.contains(&k.version) && m.current != k.version
                    })
                })
                && *self.worker.models.lock().unwrap() == c.menu;
        }
        if k.id == "steer" {
            use conversation::composer::control::{Capabilities, ControlAction};
            let action = ControlAction::Submit {
                op_id: op.op_id.to_string(),
                generation: op.generation.clone(),
                version: op.version,
                intent: SendIntent::SteerCurrent,
                expected_turn: op.expected_turn.clone(),
            };
            let caps = Capabilities {
                steer: self.worker.supports_steer && self.worker.models.lock().unwrap().steer,
                ..Default::default()
            };
            return !material
                && self.composer.subscribed
                && k.scope == self.composer.scope
                && k.revision == self.composer.revision
                && k.source == "turn"
                && k.version == "1"
                && !b.follow_up
                && b.token.is_none()
                && b.consume == (0..text.len())
                && b.args == (0..text.len())
                && !text.trim().is_empty()
                && self.draft.generation == op.generation
                && self.draft.version == op.version
                && self.validate_delivery().is_ok()
                && self
                    .check_text(text, false, &self.append_offsets, &self.history.uncertain)
                    .is_ok()
                && caps
                    .route(
                        &action,
                        self.worker_generation,
                        self.active_target().as_deref(),
                    )
                    .is_some();
        }
        let range_ok = if material {
            self.materials.ready()
                && k.source == "owner"
                && k.id == "materials"
                && b.token.is_none()
                && b.args == (0..0)
                && b.consume == (0..text.len())
                && (text.is_empty()
                    || self
                        .check_text(text, false, &self.append_offsets, &self.history.uncertain)
                        .is_ok())
                && self.materials.check(
                    &self.spec.card_id,
                    self.identity.as_deref().unwrap_or_default(),
                )
        } else {
            self.valid_compaction(op)
        };
        self.composer.subscribed
            && (if material {
                self.materials_available()
                    && self.composer.menu.material_scope
                        == self.worker.models.lock().unwrap().material_scope
            } else {
                self.composer.enabled && self.compact_available()
                    && (self.spec.provider != ProviderId::Dsh
                        || self.composer.menu == *self.worker.models.lock().unwrap())
            })
            && self.validate_delivery().is_ok()
            && op.generation == self.draft.generation
            && op.version == self.draft.version
            && op.expected_turn.is_none()
            && !b.follow_up
            && range_ok
            && k.scope == self.composer.scope
            && k.revision == self.composer.revision
            && k.version == "1"
    }

    fn stage_archive(&self, key: &crate::protocol::Key, request: u64, folder: String)
        -> Option<mpsc::Receiver<OperationOutcome>>
    {
        let c = &self.composer;
        if !c.subscribed || request == 0 || key.scope == 0 || key.scope != c.scope || key.revision != c.revision
            || key.id != "dsh-archive" || key.source != format!("dsh-archive:{}", c.discovery_seq)
            || self.spec.provider != ProviderId::Dsh || !self.composer_ready(false) || self.gate.locked()
            || !matches!(self.state, EngineState::Ready { idle: true, background_tasks: 0, .. })
            || c.archive.is_some() || c.pending.is_some() || *self.worker.models.lock().unwrap() != c.menu
        { return None; }
        let mut entries = self.live_commands()?.iter().filter(|i| i.name == "export");
        let crate::protocol::CommandSource::DshArchive { offset } = entries.next()?.source else { return None };
        if entries.next().is_some() || key.version != offset.to_string() { return None; }
        let meta = conversation::EventMeta {
            card_id: self.spec.card_id.clone(), provider: ProviderId::Dsh, session_id: self.identity.clone()?,
            generation: self.worker_generation, sequence: 0,
        };
        let id = format!("{}-archive-{request}", c.scope);
        let source = c.menu.model.as_ref()?.source.clone();
        self.worker.operation(conversation::CheckedOperation::dsh_archive(meta, id, source, offset, folder)).ok()
    }

    pub(super) fn composer_request(&mut self, request: ComposerAction) -> Vec<ConversationUpdate> {
        if let ComposerAction::McpInventory { scope, request_id } = request {
            if scope != 0
                && request_id != 0
                && self.hud_ready()
                && self.composer.subscribed
                && self.composer.scope == scope
                && self.composer.inventory.is_none()
                && matches!(
                    self.state,
                    EngineState::Ready {
                        idle: true,
                        waiting: false,
                        ..
                    }
                )
                && matches!(self.spec.provider, ProviderId::Claude | ProviderId::Codex)
            {
                self.composer.inventory = Some((
                    request_id,
                    self.worker.mcp_inventory(self.worker_generation),
                ));
                return vec![];
            }
            return vec![Composer(ComposerUpdate::McpInventory {
                scope,
                request_id,
                entries: None,
            })];
        }
        if let ComposerAction::SyncTitle {
            scope,
            ticket,
            title,
        } = request
        {
            use crate::protocol::CommandSource;
            let denied=||vec![Composer(ComposerUpdate::TitleSynced{scope,confirmed:false})];
            if self.spec.provider!=ProviderId::Claude || !self.hud_ready() || scope==0 || self.composer.scope!=scope
                || !self.composer.subscribed || self.composer.busy(&self.draft) || self.composer.permission_locked()
                || !matches!(self.state,EngineState::Ready{idle:true,waiting:false,..}) || self.validate_delivery().is_err()
                || !self.live_commands().is_some_and(|items|items.iter().filter(|i|i.name=="rename")
                        .map(|i|&i.source).eq([&CommandSource::ClaudeRename{ticket:ticket.clone()}])) {
                return denied();
            }
            let Some(session_id)=self.identity.clone() else{return denied()};
            let meta=conversation::EventMeta{card_id:self.spec.card_id.clone(),session_id,provider:self.spec.provider,
                generation:self.worker_generation,sequence:0};
            let Ok(rx)=self.worker.operation(conversation::CheckedOperation::claude_title(meta,Uuid::new_v4().to_string(),ticket,title)) else{return denied()};
            self.composer.title_sync=Some(rx);
            return vec![];
        }
        if let ComposerAction::SkillText {scope,request_id,skill} = request {
            let denied=||vec![Composer(ComposerUpdate::SkillText{scope,request_id,body:None})];
            if !self.hud_ready() || !self.composer.subscribed || scope==0 || self.composer.scope!=scope
                || self.composer.skill_text.is_some() || self.composer.permission_locked()
                || !matches!(self.state,EngineState::Ready{idle:true,waiting:false,..}) || request_id==0 {
                return denied();
            }
            let item=if let Some((name,version))=skill {
                let Some((sequence,ticket))=version.split_once(':') else {return denied()};
                if sequence!=self.composer.discovery_seq.to_string() || ticket.is_empty()
                    || !self.live_commands().is_some_and(|rows|rows.iter().filter(|row|
                        row.name==name && row.skill_ticket.as_deref()==Some(ticket)
                            && !matches!(row.source,crate::protocol::CommandSource::McpPrompt)).count()==1) { return denied(); }
                Some((name,ticket.to_owned()))
            } else {
                if self.spec.provider!=ProviderId::Claude {return denied();}
                self.composer.cancel_binding();
                None
            };
            self.composer.skill_text=Some((request_id,self.worker.skill_text(self.worker_generation,item)));
            return vec![];
        }
        if let ComposerAction::StageArchive { key, request_id, folder } = request {
            if let Some(rx) = self.stage_archive(&key, request_id, folder) {
                self.composer.archive = Some((request_id, rx));
                return vec![];
            }
            return vec![Composer(ComposerUpdate::Archive { scope: key.scope, request_id, staged: false })];
        }
        if let ComposerAction::ReadChange {scope,request_id,range}=request {
            if scope==self.composer.scope && scope!=0 && self.composer.subscribed && request_id!=0
                && self.hud_ready() && self.composer.review.is_none()
                && let Some(read)=changes::start_report(self.spec.cwd.clone(),range,self.worker.checkpoints.clone()){
                self.composer.review=Some((request_id,read));
                return vec![];
            }
            return vec![Composer(ComposerUpdate::Change{scope,request_id,result:None})];
        }
        if let ComposerAction::ViewDiff { scope, revision, request_id } = request {
            let c = &self.composer;
            if c.subscribed && scope != 0 && scope == c.scope && revision == c.revision
                && request_id != 0 && !self.gate.locked()
                && (self.composer_ready(false) || self.composer_ready(true))
            {
                // Reopening while the same read is running reuses the worker.
                if let Some((id, _)) = &mut self.composer.diff {
                    *id = request_id;
                    return vec![];
                }
                if let Some(rx) = changes::start(self.spec.cwd.clone()) {
                    self.composer.diff = Some((request_id, rx));
                    return vec![];
                }
            }
            return vec![Composer(ComposerUpdate::Diff {
                scope, request_id, changes: crate::protocol::GitChanges::Unavailable,
            })];
        }
        if let ComposerAction::CommandPanel {
            scope,
            request_id,
            input,
        } = request
        {
            if scope == 0 || scope != self.composer.scope || !self.composer.subscribed {
                return vec![];
            }
            let allowed = self.composer_ready(false) && !self.composer.permission_locked();
            return self
                .composer
                .menus
                .panel(request_id, input, allowed)
                .map(|state| {
                    Composer(ComposerUpdate::CommandPanel {
                        scope,
                        request_id,
                        state,
                    })
                })
                .into_iter()
                .collect();
        }
        if let ComposerAction::RefreshCommands { scope } = request {
            if self.composer.subscribed
                && scope != 0
                && scope == self.composer.scope
                && self.ready_identity_matches(&self.spec.card_id, None)
                && !self.worker_failed
                && !self.gate.locked()
            {
                let missing_model = self.worker.models.lock().unwrap().model.is_none();
                self.refresh_explicit(missing_model);
                let before = self.composer.menus.sequence;
                let menu = self.composer.menus.request();
                let menu = self.resolve_command_menu(menu);
                if before != self.composer.menus.sequence
                    && self.spec.provider == ProviderId::Codex
                    && self.composer_ready(false)
                {
                    self.worker.discover(self.worker_generation, true);
                }
                return vec![Composer(ComposerUpdate::Commands {
                    scope,
                    sequence: self.composer.menus.sequence,
                    menu,
                })];
            }
            return vec![Composer(ComposerUpdate::Commands {
                scope,
                sequence: self.composer.menus.sequence,
                menu: crate::protocol::CommandMenu::Unavailable,
            })];
        }
        if let ComposerAction::RetryDiscovery { scope, sequence } = request {
            let c = &self.composer;
            if c.subscribed && scope != 0 && scope == c.scope && sequence == c.discovery_seq
                && matches!(c.discovery.as_ref().and_then(Catalog::announcement).map(|s| s.as_ref()), Some(crate::protocol::Discovery::Failed))
                && self.spec.provider == ProviderId::Codex && (self.composer_ready(false) || self.composer_ready(true)) {
                self.worker.discover(self.worker_generation, true);
            }
            return vec![];
        }
        if self.materials.has_paths() {
            let scope = self.worker.models.lock().unwrap().material_scope.clone();
            self.materials.guard_paths(scope.as_deref());
        }
        if let ComposerAction::Find(ref s) | ComposerAction::Select(ref s, _) = request {
            let reject = || {
                if matches!(request, ComposerAction::Select(..)) {
                    return vec![Composer(ComposerUpdate::MaterialRejected {
                        scope: s.scope,
                        request_id: s.seq,
                    })];
                } else {
                    vec![ConversationFault::STALE.update()]
                }
            };
            let c = &self.composer;
            let Some(query) = s.word.strip_prefix('@') else {
                return reject();
            };
            if s.other
                || !c.subscribed
                || c.scope != s.scope
                || c.revision != s.revision
                || self.draft.version != s.version
                || self.draft.generation != s.generation
                || !self.materials_available()
                || self.validate_delivery().is_err()
                || self.draft.text.get(s.range.clone()) != Some(s.word.as_str())
            {
                return reject();
            }
            let session = self.identity.as_deref().unwrap_or_default();
            if matches!(request, ComposerAction::Find(_)) && self.materials.find_paths(s) {
                return vec![];
            }
            let matches = self
                .materials
                .references(&self.spec.card_id, session, query);
            if let ComposerAction::Select(_, ref key) = request {
                if key.scope != s.scope
                    || key.revision != s.revision
                    || key.version != s.seq.to_string()
                    || !self.append_offsets.is_empty()
                    || !self.history.uncertain.is_empty()
                    || key.source != "path"
                    || (self.materials.holds_selection() && !self.materials.ready())
                {
                    return reject();
                }
                let pick = matches.into_iter()
                    .find(|(r, _)| r.id == key.id && r.source == key.source)
                    .map(|(_, pick)| pick);
                let pick = pick.or_else(||self.materials.selected_path(s, key));
                let Some(pick) = pick else {
                    return reject();
                };
                self.composer.cancel_binding();
                let mut view =
                    self.materials
                        .select(s, pick, &mut self.draft, &self.spec.card_id, session);
                view.request_id = s.seq;
                return vec![Composer(ComposerUpdate::Materials(view))];
            }
            return vec![Composer(ComposerUpdate::References(
                s.clone(),
                matches.into_iter().map(|(r, _)| r).collect(),
                Default::default(),
            ))];
        }
        if let ComposerAction::Material(req) = request {
            let c = &self.composer;
            let removing = matches!(req.edit, crate::protocol::MaterialEdit::Remove(_));
            let confirming = matches!(req.edit, crate::protocol::MaterialEdit::Confirm(_));
            let rejected = || vec![Composer(ComposerUpdate::MaterialRejected {
                scope: req.scope, request_id: req.request_id,
            })];
            let version_matches = if confirming {
                req.version <= self.draft.version
            } else {
                self.draft.version == req.version
            };
            if !c.subscribed
                || req.request_id == 0
                || !self.materials.accepts(&req, c.revision)
                || c.pending.is_some()
                || c.scope != req.scope
                || self.draft.generation != req.generation
                || !version_matches
                || (!removing && (!self.materials_available() || self.validate_delivery().is_err()))
            {
                if let crate::protocol::MaterialEdit::Confirm(ref id) = req.edit {
                    self.materials.clear_pending_id(id);
                }
                return rejected();
            }
            let edit = match req.edit {
                crate::protocol::MaterialEdit::ReferenceFiles { paths, .. } => {
                    let Some(picks) = self.materials.project_references(paths) else { return rejected() };
                    crate::protocol::MaterialEdit::Preview(picks)
                }
                edit => edit,
            };
            self.composer.cancel_binding();
            let previous_version = self.draft.version;
            let previous_text = self.draft.text.clone();
            let mut view = self.materials.edit(
                edit,
                req.scope,
                &mut self.draft,
                &self.spec.card_id,
                self.identity.as_deref().unwrap_or_default(),
            );
            view.request_id = req.request_id;
            // A new authoritative draft replaces the desktop editor when text
            // changed. Pure attachment version bumps preserve edit history.
            if previous_version != self.draft.version {
                self.quit_draft.changed(self.draft.text.is_empty() && !self.materials.occupied());
                if previous_text != self.draft.text {
                    self.history.reset_generation();
                }
                return vec![
                    ConversationUpdate::Draft(self.draft.clone()),
                    Composer(ComposerUpdate::Materials(view)),
                ];
            }
            return vec![Composer(ComposerUpdate::Materials(view))];
        }
        if let ComposerAction::Stop {
            scope,
            revision,
            op_id,
            expected_turn,
        } = request
        {
            use conversation::composer::control::{Capabilities, ControlAction};
            let id = format!("{scope}-{op_id}");
            let action = ControlAction::Stop {
                op_id: id.clone(),
                generation: self.worker_generation,
                expected_turn: expected_turn.clone(),
            };
            let caps = Capabilities {
                stop: self.can_interrupt(),
                ..Default::default()
            };
            let c = &self.composer;
            if c.subscribed
                && scope == c.scope
                && revision == c.revision
                && op_id > c.last_id
                && c.stop.is_none()
                && (c.pending.as_ref().is_none_or(|(op, _)| op.binding.key.id == "compact") || c.material_turn.is_some())
                && self.pending.is_none()
                && caps
                    .route(
                        &action,
                        self.worker_generation,
                        self.active_target().as_deref(),
                    )
                    .is_some()
            {
                self.composer.last_id = op_id;
                let meta = conversation::EventMeta {
                    card_id: self.spec.card_id.clone(),
                    provider: self.spec.provider,
                    session_id: self.identity.clone().unwrap_or_default(),
                    generation: self.worker_generation,
                    sequence: 0,
                };
                let stop = if let Some(original) = self.composer.material_turn.clone() {
                    self.worker.interrupt_material(original, expected_turn)
                } else {
                    self.worker.operation(conversation::CheckedOperation::turn(
                        meta,
                        id,
                        expected_turn,
                        None,
                    ))
                };
                if let Ok(rx) = stop {
                    self.composer.stop = Some((op_id, rx));
                    return vec![];
                }
            }
            return vec![Composer(ComposerUpdate::Stopped {
                op_id,
                outcome: OperationOutcome::Rejected,
            })];
        }
        let ComposerAction::Bind(op) = request else {
            return self.subscribe();
        };
        let op_id = op.op_id;
        let receipt = op.receipt(&self.spec.card_id);
        if op.binding.key.id == "materials"
            && self.materials.occupied()
            && !self.materials.check(
                &self.spec.card_id,
                self.identity.as_deref().unwrap_or_default(),
            )
        {
            let view = self.materials.redacted(self.composer.scope, &self.draft);
            return vec![
                Composer(ComposerUpdate::Materials(view)),
                Composer(ComposerUpdate::Bound {
                    receipt, op_id,
                    accepted: false,
                }),
            ];
        }
        let accepted = op_id > self.composer.last_id && self.composer.pending.is_none()
            && self.validates(&op);
        if accepted {
            self.composer.last_id = op_id;
            self.composer.cancel_binding();
            if let Some(mode) = op.mode_operation(&self.spec.card_id) {
                self.composer.transition = ModeTransition::Binding(mode);
            }
            self.composer.bound = Some(op);
        }
        vec![Composer(ComposerUpdate::Bound { receipt, op_id, accepted })]
    }

    pub(super) fn permission_notice(&self) -> Option<ConversationUpdate> {
        (self.composer.can_recheck_permission() && matches!(self.state,
            EngineState::Ready { idle: true, waiting: false, root_running: false, background_tasks: 0 }
                | EngineState::Stopped))
            .then_some(ConversationUpdate::Restore(RestoreStatus::Blocked(RestoreReason::PermissionUnreadable)))
    }

    fn permission_unconfirmed(&mut self, op: &Submit) -> Vec<ConversationUpdate> {
        let op_id = op.op_id;
        let receipt = op.receipt(&self.spec.card_id);
        self.composer.uncertain.push(op.clone());
        if let Some(mode) = op.mode_operation(&self.spec.card_id) {
            self.composer.transition = ModeTransition::Unconfirmed(mode);
        }
        if let Some(current) = &mut self.gate.current {
            current.facts.permission = None;
        }
        let mut updates = vec![Composer(ComposerUpdate::Result { receipt, op_id, outcome: OperationOutcome::Unknown })];
        updates.extend(self.permission_notice());
        updates
    }

    fn tracks_selection(&self) -> bool {
        match self.spec.provider {
            ProviderId::Dsh => true,
            ProviderId::Codex => self.gate.managed_codex.is_some()
                && self.gate.current.as_ref().is_some_and(|b| verified_settings(&b.facts)),
            ProviderId::Antigravity => self.gate.current.as_ref().is_some_and(|b| {
                b.facts.confirmed
                    && b.facts.permission.is_some()
                    && (b.facts.effort.is_some() || b.fingerprint.contains("\ngateway:"))
            }),
            ProviderId::Claude => self
                .gate
                .current
                .as_ref()
                .is_some_and(|b| b.facts.route.is_some() && b.facts.token_source.is_some()),
        }
    }

    fn save_selection(&self, store: Option<(&Connection, &str)>, op: &Submit) -> Result<(String, Option<String>)> {
        let (db, generation) = store.context("Missing settings store")?;
        let (binding, worker) = self.composer.permission_binding.as_ref().context("Missing Ready binding")?;
        let baseline = self.gate.current.as_ref().context("Missing settings baseline")?;
        let current = &baseline.facts;
        ensure!(*worker == self.worker_generation && self.binding_recorded
            && self.identity.as_ref() == Some(&current.id), "Conversation worker changed");
        let (provider, model, effort) = {
            let menu = self.worker.models.lock().unwrap();
            let model = menu.model.as_ref().context("Missing model")?;
            let effort = menu.reasoning.as_ref();
            if op.binding.key.id == "model-value" {
                ensure!(model.current == op.binding.key.version, "Selection changed");
            } else {
                let selected_effort = effort.context("Missing reasoning effort")?;
                ensure!(selected_effort.current == op.binding.key.version, "Selection changed");
            }
            let provider = match self.spec.provider {
                ProviderId::Dsh => {
                    if let Some(effort) = effort {
                        ensure!(model.source == effort.source, "DSH settings changed");
                    }
                    sessions::SelectionProvider::Dsh {
                        created: current.dsh_created.context("Missing DSH creation time")?,
                    }
                }
                ProviderId::Codex => {
                    let effort = effort.context("Missing reasoning effort")?;
                    let source = model.source.strip_suffix(":model").context("Missing Codex model source")?;
                    ensure!(!source.is_empty() && effort.source.strip_suffix(":effort") == Some(source)
                        && self.permission_source(&menu).is_some(), "Codex settings changed");
                    sessions::SelectionProvider::Codex
                }
                ProviderId::Antigravity => {
                    if let Some(effort) = effort {
                        ensure!(model.source == effort.source, "Antigravity settings changed");
                    } else {
                        ensure!(
                            baseline.fingerprint.contains("\ngateway:"),
                            "Missing Antigravity reasoning effort"
                        );
                    }
                    ensure!(self.live_permission(&menu) == current.permission,
                        "Antigravity settings changed");
                    sessions::SelectionProvider::Antigravity
                }
                ProviderId::Claude => {
                    let stamp = model
                        .source
                        .strip_prefix("claude:settings:")
                        .context("Missing Claude model source")?;
                    ensure!(!stamp.is_empty(), "Invalid Claude model source");
                    if let Some(effort) = effort {
                        ensure!(
                            effort.source.strip_prefix("claude:effort:") == Some(stamp),
                            "Claude settings changed"
                        );
                    }
                    sessions::SelectionProvider::Claude
                }
            };
            (
                provider,
                model.current.clone(),
                effort.map(|entry| entry.current.clone()),
            )
        };
        sessions::write_conversation_selection(db, sessions::ConversationSelection {
            card: &self.spec.card_id, native: &current.id, binding, generation, cwd: &self.spec.cwd,
            run: self.conversation_run_id.as_deref().context("Missing conversation run")?, provider,
            model: &model, effort: effort.as_deref(),
        })?;
        Ok((model, effort))
    }

    fn persist_permission(&self, store: Option<(&Connection, &str)>, op: &Submit, verified: Option<&str>) -> Result<()> {
        let (db, generation) = store.context("Missing permission store")?;
        let (binding, worker) = self.composer.permission_binding.as_ref().context("Missing Ready binding")?;
        ensure!(*worker == self.worker_generation && self.binding_recorded, "Conversation worker changed");
        sessions::write_conversation_permission(db, sessions::ConversationPermissionWrite {
            provider: provider_kind(self.spec.provider),
            card: &self.spec.card_id,
            native: self.identity.as_deref().context("Missing conversation identity")?,
            cwd: &self.spec.cwd,
            run: self.conversation_run_id.as_deref().context("Missing conversation run")?,
            generation,
            binding,
            ticket: self.composer.permission_ticket.as_deref().context("Missing permission ticket")?,
            codex_target: (self.spec.provider == ProviderId::Codex).then_some(op.binding.key.version.as_str()),
        }, verified)
    }

    pub(super) fn needs_antigravity_bypass_reconnect(&self, op: &Submit) -> bool {
        self.spec.provider == ProviderId::Antigravity
            && op.changes_policy()
            && op.binding.key.id == "permission-value"
            && (op.binding.key.version == "bypassPermissions"
                || self.composer.permission
                    == Some(crate::protocol::PermissionFact::Antigravity(
                        crate::protocol::AgMode::BypassPermissions,
                    )))
    }

    pub(super) fn begin_antigravity_bypass_switch(
        &mut self,
        op: &Submit,
        generation: &str,
        version: u64,
        store: Option<(&Connection, &str)>,
        root: &Path,
    ) -> std::result::Result<String, Vec<ConversationUpdate>> {
        let op_id = op.op_id;
        let receipt = op.receipt(&self.spec.card_id);
        let rejected = || {
            vec![Composer(ComposerUpdate::Result {
                receipt: receipt.clone(),
                op_id,
                outcome: OperationOutcome::Rejected,
            })]
        };
        if let Some((old, outcome)) = &self.composer.last_result
            && old == op
            && generation == op.generation
            && version == op.version
        {
            return Err(vec![Composer(ComposerUpdate::Result {
                receipt: receipt.clone(),
                op_id,
                outcome: *outcome,
            })]);
        }
        if self.composer.uncertain.contains(op) {
            return Err(vec![Composer(ComposerUpdate::Result {
                receipt: receipt.clone(),
                op_id,
                outcome: OperationOutcome::Unknown,
            })]);
        }
        if (!op.is_session_switch() && (op.generation != generation || op.version != version))
            || self.composer.pending.is_some()
            || op_id != self.composer.last_id
            || self.composer.bound.as_ref() != Some(op)
            || !self.validates(op)
        {
            if self.composer.bound.as_ref() == Some(op) {
                self.composer.cancel_binding();
            }
            return Err(rejected());
        }
        if self.checkpoint_permission_draft(root).is_err() {
            self.composer.cancel_binding();
            return Err(rejected());
        }
        self.composer.cancel_binding();
        let target = op.binding.key.version.clone();
        if self.binding_recorded {
            self.composer.permission_ticket = Some(Uuid::new_v4().to_string());
            if self.persist_permission(store, op, None).is_err()
                || self.persist_permission(store, op, Some(&target)).is_err()
            {
                return Err(self.permission_unconfirmed(op));
            }
            self.composer.permission_ticket = None;
        }
        self.controls.invalidate();
        self.composer.last_result = Some((op.clone(), OperationOutcome::Applied));
        Ok(target)
    }

    #[cfg(test)]
    pub(super) fn submit_operation(&mut self, op: Submit, generation: &str, version: u64) -> Vec<ConversationUpdate> {
        self.submit_with_store(op, generation, version, None, None)
    }

    pub(super) fn submit_with_store(
        &mut self,
        op: Submit,
        generation: &str,
        version: u64,
        store: Option<(&Connection, &str)>,
        root: Option<&Path>,
    ) -> Vec<ConversationUpdate> {
        let op_id = op.op_id;
        let receipt = op.receipt(&self.spec.card_id);
        let rejected = || {
            vec![Composer(ComposerUpdate::Result {
                receipt: receipt.clone(),
                op_id,
                outcome: OperationOutcome::Rejected,
            })]
        };
        if self
            .composer
            .pending
            .as_ref()
            .is_some_and(|(pending, _)| pending == &op)
        {
            return vec![];
        }
        if let Some((old, outcome)) = &self.composer.last_result
            && old == &op
            && generation == op.generation
            && version == op.version
        {
            return vec![Composer(ComposerUpdate::Result {
                receipt: receipt.clone(), op_id,
                outcome: *outcome,
            })];
        }
        if self.composer.uncertain.contains(&op) {
            return vec![Composer(ComposerUpdate::Result {
                receipt: receipt.clone(), op_id,
                outcome: OperationOutcome::Unknown,
            })];
        }
        if (!(op.is_session_switch() || op.controls_goal_readonly() && !op.consumes_draft())
                && (op.generation != generation || op.version != version))
            || self.composer.pending.is_some()
            || op_id != self.composer.last_id
            || self.composer.bound.as_ref() != Some(&op)
            || !self.validates(&op)
        {
            // Even a transient wait invalidates this specific user confirmation.
            if (op.mode_operation(&self.spec.card_id).is_some() || matches!(op.binding.key.id.as_str(), "dsh-feedback" | "codex-feedback" | "claude-plugins")
                || op.binding.key.source == "mcp") && self.composer.bound.as_ref() == Some(&op) {
                self.composer.cancel_binding();
            }
            let mut updates = rejected();
            if self.composer.bound.as_ref() == Some(&op)
                && op.binding.key.id == "materials"
                && !self.materials.check(
                    &self.spec.card_id,
                    self.identity.as_deref().unwrap_or_default(),
                )
            {
                updates.insert(
                    0,
                    Composer(ComposerUpdate::Materials(
                        self.materials.redacted(self.composer.scope, &self.draft),
                    )),
                );
                self.composer.cancel_binding();
            }
            return updates;
        }
        let binding = std::mem::take(&mut self.composer.transition);
        self.composer.cancel_binding();
        let meta = conversation::EventMeta {
            card_id: self.spec.card_id.clone(),
            provider: self.spec.provider,
            session_id: self.identity.clone().unwrap(),
            generation: self.worker_generation,
            sequence: 0,
        };
        let id = format!("{}-{op_id}", self.composer.scope);
        let action = if let Some(decision) = &op.goal {
            let Some((ticket, objective)) = self.goal_target(&op) else { return rejected() };
            conversation::CheckedOperation::session_goal(meta, id, ticket.into(), decision.choice(), objective.into())
        } else if op.binding.key.id=="codex-feedback" {
            let Some(note)=op.feedback.as_ref() else{return rejected();};
            conversation::CheckedOperation::codex_feedback(meta,id,op.binding.key.version.clone(),note.clone())
        } else if op.binding.key.id == "dsh-feedback" {
            let Some(preview) = self.feedback_target(&op) else { return rejected() };
            let Some(note) = op.feedback.as_ref() else { return rejected() };
            let Some(menu) = &self.composer.menu.model else { return rejected() };
            conversation::CheckedOperation::dsh_feedback(meta, id, menu.source.clone(), preview, note.clone())
        } else if op.binding.key.id == "claude-plugins" {
            conversation::CheckedOperation::claude_plugins(meta, id, op.binding.key.version.clone())
        } else if op.binding.key.id == "acp-usage" {
            let Some(revision) = self.acp_revision(&op, "usage") else { return rejected() };
            conversation::CheckedOperation::antigravity_usage(meta, id, revision)
        } else if op.binding.key.id == "acp-plan" {
            let Some(revision) = self.acp_revision(&op, "plan") else { return rejected() };
            let Some(task) = op.binding.antigravity_plan_task(&self.draft.text) else { return rejected() };
            conversation::CheckedOperation::antigravity_plan(meta, id, revision, task.into())
        } else if op.binding.key.id == "codex-review" {
            let Some(target) = op.binding.review_target(&self.draft.text) else { return rejected() };
            conversation::CheckedOperation::review(meta, id, op.binding.key.version.clone(), target)
        } else if matches!(op.binding.key.id.as_str(), "codex-skill" | "dsh-skill" | "claude-skill" | "acp-skill") {
            let Some((name, ticket)) = self.skill_target(&op) else { return rejected() };
            let prefix = if self.spec.provider == ProviderId::Codex { '$' } else { '/' };
            let text = if op.binding.token.is_some() { self.draft.text.clone() }
                else if op.binding.consume.is_empty() { format!("{prefix}{name}") }
                else { format!("{prefix}{name} {}", self.draft.text) };
            conversation::CheckedOperation::skill(meta, id, op.binding.key.source.clone(), name.into(), ticket.into(), text)
        } else if op.changes_policy() {
            let (Some(from), Some(source)) = (self.composer.permission, self.permission_source(&self.composer.menu).map(str::to_owned))
                else { return rejected() };
            let Some(root) = root else { return rejected() };
            if self.checkpoint_permission_draft(root).is_err() {
                return rejected();
            }
            self.composer.permission_ticket = Some(Uuid::new_v4().to_string());
            if self.persist_permission(store, &op, None).is_err() {
                return self.permission_unconfirmed(&op);
            }
            if op.binding.sends_plan_task() {
                let task = self.draft.text[op.binding.args.clone()].trim_end().to_owned();
                conversation::CheckedOperation::dsh_plan_task(meta, id, source, task)
            } else if op.binding.key.id == "session-plan" {
                conversation::CheckedOperation::session_plan(meta, id, source, op.binding.key.version == "plan-off")
            } else if let Some(target) = CodexProfile::from_id(&op.binding.key.version) {
                conversation::CheckedOperation::codex_profile(meta, id, source, from, target)
            } else if matches!(
                self.spec.provider,
                ProviderId::Claude | ProviderId::Dsh | ProviderId::Antigravity
            ) {
                conversation::CheckedOperation::permission_target(
                    meta,
                    id,
                    source,
                    from,
                    op.binding.key.version.clone(),
                )
            } else {
                conversation::CheckedOperation::permission(meta, id, source, from)
            }
        } else if let Some(menu) = self.composer.setting(&op.binding.key.id) {
            conversation::CheckedOperation::model(meta, id, menu, op.binding.key.version.clone())
        } else if let Some(turn) = op.expected_turn.clone() {
            conversation::CheckedOperation::turn(meta, id, turn, Some(self.draft.text.clone()))
        } else if self.materials.occupied() {
            let mut write = self.materials.write(&meta, self.draft.text.clone());
            write.scope = self.composer.menu.material_scope.clone();
            conversation::CheckedOperation::materials(meta, id, write)
        } else if self.spec.provider == ProviderId::Dsh {
            let Some(menu) = &self.composer.menu.model else { return rejected() };
            conversation::CheckedOperation::dsh_compact(meta, id, menu.source.clone())
        } else if self.spec.provider == ProviderId::Claude {
            let summary = (!op.binding.args.is_empty()).then(|| self.draft.text[op.binding.args.clone()].to_owned());
            conversation::CheckedOperation::claude_compact(meta, id, summary)
        } else if self.spec.provider == ProviderId::Antigravity {
            let Some(revision) = self.acp_revision(&op, "compact") else { return rejected() };
            let task = op.binding.follow_up.then(|| self.draft.text[op.binding.args.clone()].trim_end().to_owned());
            conversation::CheckedOperation::antigravity_compact(meta, id, revision, task)
        } else {
            conversation::CheckedOperation::compact(meta, id)
        };
        let Ok(reply) = self.worker.operation(action) else {
            if self.composer.permission_locked() {
                return self.permission_unconfirmed(&op);
            }
            return rejected();
        };
        // Codex keeps a new thread in memory even after a settings write.
        // Pending, unverified and failed settings cannot reserve a new thread.
        let settings = matches!(
            op.binding.key.id.as_str(),
            "model-value" | "effort-value" | "speed-value"
        ) || op.changes_policy();
        // A query or local NoHistory result must not make a new in-memory
        // session appear resumable. Actual turns are also observed live.
        let compact = op.binding.key.id == "compact" && self.spec.provider != ProviderId::Dsh;
        self.submitted |= !matches!(op.binding.key.id.as_str(), "acp-usage" | "claude-plugins") && !compact
            && (!settings || self.spec.provider != ProviderId::Codex
            || self.permission_source(&self.composer.menu).is_none());
        if settings {
            // A switch must obtain a fresh source snapshot even after an uncertain write.
            self.controls.invalidate();
        }
        if op.binding.key.id == "materials" {
            self.composer.sent_items = self
                .materials
                .anchored()
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            if self.spec.provider == ProviderId::Antigravity {
                self.composer.material_turn = Some(format!("{}-{op_id}", self.composer.scope));
            }
        }
        self.composer.transition = binding;
        self.composer.transition.commit(&receipt);
        self.composer.pending = Some((op, reply));
        vec![]
    }

    fn poll_late_material(&mut self, updates: &mut Vec<ConversationUpdate>) {
        let Some(late) = self.composer.late.take() else {
            return;
        };
        match late.reply.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                self.composer.late = Some(late);
                return;
            }
            Ok(OperationOutcome::Accepted) => {}
            _ => return,
        }
        let op = late.op;
        if op.binding.key.scope != self.composer.scope
            || op.generation != self.draft.generation
            || !self.composer.uncertain.contains(&op)
        {
            return;
        }
        self.composer.uncertain.retain(|old| old != &op);
        if let Some((last, outcome)) = &mut self.composer.last_result
            && last == &op
        {
            *outcome = OperationOutcome::Accepted;
        }
        if self.materials.is_redacted_batch(&late.items) {
            self.materials.consumed();
            if self.draft.version == op.version {
                self.set_draft(String::new());
                updates.push(ConversationUpdate::Draft(self.draft.clone()));
            }
        }
        updates.push(Composer(ComposerUpdate::Result {
            receipt: op.receipt(&self.spec.card_id),
            op_id: op.op_id,
            outcome: OperationOutcome::Accepted,
        }));
    }

    fn resolve_command_menu(
        &self,
        menu: crate::protocol::CommandMenu,
    ) -> crate::protocol::CommandMenu {
        use crate::protocol::{CommandItem, CommandMenu, Discovery};
        if !matches!(menu, CommandMenu::Unavailable)
            || self.spec.provider != ProviderId::Claude
            || self.worker_failed
            || !self.ready_identity_matches(&self.spec.card_id, None)
        {
            return menu;
        }
        let announced = self
            .composer
            .discovery
            .as_ref()
            .and_then(Catalog::announcement)
            .cloned()
            .or_else(|| {
                self.worker
                    .discovery
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|(generation, _)| *generation == self.worker_generation)
                    .map(|(_, snapshot)| snapshot.clone())
            });
        let Some(announced) = announced else {
            return menu;
        };
        let Discovery::Ready(entries) = announced.as_ref() else {
            return menu;
        };
        let mut seen = std::collections::HashSet::new();
        let items: Vec<CommandItem> = entries
            .iter()
            .filter(|entry| seen.insert(entry.name.clone()))
            .map(|entry| CommandItem {
                name: entry.name.clone(),
                description: String::new(),
                panel: false,
            })
            .collect();
        if items.is_empty() {
            menu
        } else {
            CommandMenu::Ready(items)
        }
    }

    fn poll_discovery(&mut self, updates: &mut Vec<ConversationUpdate>, replay: bool) {
        if !self.composer.discovering {
            return;
        }
        let next = self
            .worker
            .discovery
            .lock()
            .unwrap()
            .clone()
            .filter(|(generation, _)| {
                *generation == self.worker_generation
                    && !self.worker_failed
                    && self.ready_identity_matches(&self.spec.card_id, None)
            })
            .map(|(_, snapshot)| snapshot);
        let c = &mut self.composer;
        match (&next, c.discovery.as_ref().and_then(Catalog::announcement)) {
            (None, None) => return,
            (Some(a), Some(b)) if !replay && std::sync::Arc::ptr_eq(a, b) => return,
            _ => {}
        }
        c.discovery_seq += 1;
        updates.push(Composer(ComposerUpdate::Discovery {
            scope: c.scope,
            sequence: c.discovery_seq,
            snapshot: next
                .as_deref()
                .cloned()
                .unwrap_or(crate::protocol::Discovery::Unsupported),
        }));
        let scope = Scope {
            provider: self.spec.provider,
            scope_id: c.scope,
        };
        c.discovery
            .get_or_insert_with(|| Catalog::new(scope))
            .replace_announcement(scope, next);
        if let Some(goal) = self.live_goal(&self.composer.menu) {
            self.composer.facts.goal = Some(goal);
        }
    }

    #[cfg(test)]
    pub(super) fn poll_composer(&mut self, updates: &mut Vec<ConversationUpdate>) {
        self.poll_composer_with_store(updates, None);
    }

    pub(super) fn poll_composer_with_store(&mut self, updates: &mut Vec<ConversationUpdate>, store: Option<(&Connection, &str)>) {
        self.poll_late_material(updates);
        if let Some((id,reply))=&self.composer.inventory{
            let request_id=*id;
            if let Some(entries)=match reply.try_recv(){
                Ok(v)=>Some(v),Err(mpsc::TryRecvError::Empty)=>None,Err(_)=>Some(None),
            }{
                self.composer.inventory=None;
                updates.push(Composer(ComposerUpdate::McpInventory{scope:self.composer.scope,request_id,entries}));
            }
        }
        if let Some(reply)=&self.composer.title_sync {
            let confirmed=match reply.try_recv(){
                Ok(outcome)=>Some(outcome==OperationOutcome::Applied),
                Err(mpsc::TryRecvError::Disconnected)=>Some(false),
                _=>None,
            };
            if let Some(confirmed)=confirmed{
                self.composer.title_sync=None;
                updates.push(Composer(ComposerUpdate::TitleSynced{scope:self.composer.scope,confirmed}));
            }
        }
        if let Some((id,reply))=&self.composer.skill_text {
            let request_id=*id;
            if let Some(body)=match reply.try_recv() {
                Ok(value)=>Some(value),
                Err(mpsc::TryRecvError::Disconnected)=>Some(None),
                _=>None,
            } {
                self.composer.skill_text=None;
                updates.push(Composer(ComposerUpdate::SkillText{scope:self.composer.scope,request_id,body}));
            }
        }
        if let Some((request_id, state)) = self.composer.menus.poll_panel() {
            updates.push(Composer(ComposerUpdate::CommandPanel {
                scope: self.composer.scope,
                request_id,
                state,
            }));
        }
        if let Some(menu) = self.composer.menus.poll() {
            let menu = self.resolve_command_menu(menu);
            updates.push(Composer(ComposerUpdate::Commands {
                scope: self.composer.scope,
                sequence: self.composer.menus.sequence,
                menu,
            }));
        }
        if let Some((request_id, rx)) = &self.composer.archive {
            let staged = match rx.try_recv() {
                Ok(result) => Some(result == OperationOutcome::Applied && !self.gate.locked()),
                Err(mpsc::TryRecvError::Disconnected) => Some(false),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(staged) = staged {
                updates.push(Composer(ComposerUpdate::Archive {
                    scope: self.composer.scope, request_id: *request_id, staged,
                }));
                self.composer.archive = None;
            }
        }
        if let Some((request_id,rx))=&self.composer.review {
            let id=*request_id;
            if let Some(result)=match rx.try_recv(){
                Ok(v)=>Some(v),
                Err(mpsc::TryRecvError::Disconnected)=>Some(None),
                _=>None,
            } {
                self.composer.review=None;
                updates.push(Composer(ComposerUpdate::Change{scope:self.composer.scope,request_id:id,result}));
            }
        }
        if let Some((request_id, rx)) = &self.composer.diff {
            let changes = match rx.try_recv() {
                Ok(changes) if !self.gate.locked() => Some(changes),
                Err(mpsc::TryRecvError::Empty) => None,
                _ => Some(crate::protocol::GitChanges::Unavailable),
            };
            if let Some(changes) = changes {
                updates.push(Composer(ComposerUpdate::Diff {
                    scope: self.composer.scope, request_id: *request_id, changes,
                }));
                self.composer.diff = None;
            }
        }
        if let Some((op_id, rx)) = &self.composer.stop {
            let outcome = match rx.try_recv() {
                Ok(o) => Some(o),
                Err(mpsc::TryRecvError::Disconnected) => Some(OperationOutcome::Unknown),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(outcome) = outcome {
                updates.push(Composer(ComposerUpdate::Stopped {
                    op_id: *op_id,
                    outcome,
                }));
                self.composer.stop = None;
            }
        }
        if self.composer.subscribed {
            let paths_changed = {
                let scope = if self.materials.has_paths() {
                    self.worker.models.lock().unwrap().material_scope.clone()
                } else {
                    self.composer.menu.material_scope.clone()
                };
                let changed = self.materials.poll_paths(
                    store.map(|(db, _)| db), self.worker_generation, scope.as_deref(),
                );
                if self.materials.take_path_revocation() && self.materials.occupied()
                    && self.composer.menu.material_scope == scope {
                    updates.push(Composer(ComposerUpdate::Materials(
                        self.materials.redacted(self.composer.scope, &self.draft),
                    )));
                }
                changed
            };
            let first_publish = self.composer.scope == 0;
            let changed = paths_changed || self.composer.advertised != self.active_target()
                || first_publish
                || self.composer.materials_enabled != self.materials_available()
                || self.composer.enabled != self.compact_available();
            let next = {
                let live = self.worker.models.lock().unwrap();
                (changed || self.composer.menu != *live
                    || self.composer.permission != self.visible_permission(&live)
                    || (self.spec.provider == ProviderId::Codex && self.composer.permission.is_some()
                        && self.composer.codex_approval_change != self.permission_source(&live).is_some()))
                    .then(|| live.clone())
            };
            if let Some(live) = next {
                if self.composer.menu.model.is_some() && live.model.is_none() {
                    self.composer.requested = false;
                }
                self.catalog(live, updates);
                if first_publish && self.outbox.has_saved() {
                    updates.push(self.outbox.update(None));
                }
            }
            if let Some((db, _)) = store
                && let Some((s, rows, coverage)) = self.materials.path_reply(db, self.worker_generation)
                && self.composer.scope == s.scope && self.composer.revision == s.revision
                && self.draft.version == s.version && self.draft.generation == s.generation
                && self.materials_available() && self.validate_delivery().is_ok() {
                updates.push(Composer(ComposerUpdate::References(s, rows, coverage)));
            }
            self.refresh_if_needed();
            self.poll_discovery(updates, false);
        }
        let Some((op, rx)) = &self.composer.pending else {
            return;
        };
        let outcome = match rx.try_recv() {
            Ok(o) => o,
            Err(mpsc::TryRecvError::Disconnected) => OperationOutcome::Unknown,
            Err(mpsc::TryRecvError::Empty) => return,
        };
        let receipt = op.receipt(&self.spec.card_id);
        if op.mode_operation(&self.spec.card_id).is_some()
            && (receipt.scope != self.composer.scope || !self.composer.transition.await_readback(&receipt))
        {
            self.composer.pending = None;
            return;
        }
        // An unanswered read-only query never needs a delivery lock.
        // ACP keeps its own prompt busy until it finishes or disconnects.
        let outcome = if op.binding.key.id == "acp-usage" && outcome == OperationOutcome::Unknown {
            OperationOutcome::Rejected
        } else if op.changes_policy() {
            // The reply and the catalog are published separately. Re-check the
            // same generation at settlement; never promote an old grant on timeout.
            let live = {
                let menu = self.worker.models.lock().unwrap();
                self.live_permission(&menu).filter(|_| self.spec.provider != ProviderId::Codex
                    || menu.material_scope.as_deref().is_some_and(|scope| scope.starts_with("codex-approval:")))
            };
            let key = &op.binding.key;
            let observed = live.and_then(|fact| {
                if key.id == "session-plan" {
                    Some(if fact.planning()? { "plan-on" } else { "plan-off" })
                } else if CodexProfile::from_id(&key.version).is_some() {
                    fact.codex_profile().map(CodexProfile::id)
                } else if matches!(
                    self.spec.provider,
                    ProviderId::Claude | ProviderId::Dsh | ProviderId::Antigravity
                ) {
                    fact.permission_mode_id(self.spec.provider)
                } else {
                    fact.plan_change(self.spec.provider).map(|pair| pair.0)
                }
            });
            // Rejection alone cannot attest that the old mode survived.
            let verified = observed.filter(|current| match outcome {
                OperationOutcome::Applied => *current == key.version,
                // A definitive rejection can close the durable ticket only if
                // this worker still attests the complete original policy.
                OperationOutcome::Rejected => *current != key.version
                    && live == self.composer.facts.permission,
                _ => false,
            });
            let settled = if let Some(mode) = verified
                && self.persist_permission(store, op, Some(mode)).is_ok()
            {
                self.composer.permission_ticket = None;
                if self.spec.provider == ProviderId::Claude {
                    self.launch_metadata["permissionMode"] = json!(mode);
                }
                outcome
            } else {
                OperationOutcome::Unknown
            };
            if let Some(current) = &mut self.gate.current {
                current.facts.permission = if settled == OperationOutcome::Unknown { None } else { live };
                if settled == OperationOutcome::Applied && let Some(target) = CodexProfile::from_id(&key.version) {
                    current.facts.network = target.network();
                    current.facts.read_scope = target.read_scope();
                }
            }
            settled
        } else if outcome == OperationOutcome::Applied && self.tracks_selection()
            && matches!(op.binding.key.id.as_str(), "model-value" | "effort-value")
        {
            match self.save_selection(store, op) {
                Ok((model, effort)) => {
                    self.launch_metadata["model"] = json!(model);
                    if self.spec.provider == ProviderId::Claude {
                        if let Some(level) = &effort {
                            self.launch_metadata["effort"] = json!(level);
                        } else if let Some(obj) = self.launch_metadata.as_object_mut() {
                            obj.remove("effort");
                        }
                        if let (Some((db, _)), Some(role), Some(provider_id)) = (
                            store,
                            model.strip_prefix("matou-role/"),
                            self.launch_metadata["providerConfigId"]
                                .as_str()
                                .filter(|s| !s.is_empty()),
                        ) {
                            let key = matou_native_core::provider_config::AgentTarget {
                                source: format!("claude-role/{role}/claude-code"),
                                provider_id: provider_id.to_owned(),
                                model: model.clone(),
                            };
                            let _ = ShellOwner::save_card_effort(
                                db,
                                &self.spec.card_id,
                                "claude-code",
                                &key,
                                effort.as_deref(),
                            );
                        }
                    } else {
                        if let Some(level) = &effort {
                            if self.launch_metadata.get("providerSource").is_some()
                                || self.launch_metadata.get("agentEffort").is_some()
                            {
                                self.launch_metadata["agentEffort"] = json!(level);
                            }
                            if self.spec.provider == ProviderId::Codex
                                && self.launch_metadata.get("reasoningEffort").is_some()
                            {
                                self.launch_metadata["reasoningEffort"] = json!(level);
                            }
                        } else if let Some(obj) = self.launch_metadata.as_object_mut() {
                            obj.remove("agentEffort");
                        }
                    }
                    if let Some(current) = &mut self.gate.current {
                        current.facts.model = Some(model);
                        current.facts.effort = effort;
                    }
                    outcome
                }
                Err(_) => OperationOutcome::Unknown,
            }
        } else {
            outcome
        };
        self.submitted |= (!matches!(op.binding.key.id.as_str(), "acp-usage" | "claude-plugins")
            && !matches!(outcome, OperationOutcome::Applied | OperationOutcome::NoHistory))
            || (op.binding.key.id == "compact" && outcome == OperationOutcome::Applied);
        let op_id = op.op_id;
        // RPC acceptance proves delivery only. Without an attributable
        // completion keep the typed command intact and block blind retries.
        self.composer.last_result = Some((op.clone(), outcome));
        if outcome == OperationOutcome::Unknown && op.binding.key.id != "claude-plugins"
            || (outcome == OperationOutcome::Accepted && op.binding.key.id == "compact")
        {
            self.composer.uncertain.push(op.clone());
        }
        let material = op.binding.key.id == "materials";
        if material
            && outcome == OperationOutcome::Rejected
            && !self.materials.check(
                &self.spec.card_id,
                self.identity.as_deref().unwrap_or_default(),
            )
        {
            updates.push(Composer(ComposerUpdate::Materials(
                self.materials.redacted(self.composer.scope, &self.draft),
            )));
        }
        let same_batch = material
            && self.draft.generation == op.generation
            && self
                .materials
                .anchored()
                .iter()
                .map(|(id, _)| id)
                .eq(self.composer.sent_items.iter());
        if material {
            if outcome != OperationOutcome::Unknown {
                self.composer.material_turn = None;
            }
            if same_batch && outcome == OperationOutcome::Accepted {
                self.materials.consumed();
            } else if same_batch && outcome == OperationOutcome::Unknown {
                // Body edits must not turn an unconfirmed attachment into a fresh send.
                self.materials.revoke();
                updates.push(Composer(ComposerUpdate::Materials(
                    self.materials.redacted(self.composer.scope, &self.draft),
                )));
            }
        }
        let consume = (outcome == OperationOutcome::Accepted
            && (same_batch || op.expected_turn.is_some()
                || (matches!(op.binding.key.id.as_str(), "codex-skill" | "dsh-skill" | "claude-skill" | "acp-skill" | "codex-review" | "acp-plan" | "native-goal") && op.consumes_draft()))
            || outcome == OperationOutcome::CompactedTaskUnknown && op.binding.token.is_some()
            || matches!(outcome, OperationOutcome::Usage(_)) && op.binding.key.id == "acp-usage"
                && op.binding.token.is_some()
            || outcome == OperationOutcome::Applied && (matches!(op.binding.key.id.as_str(), "compact" | "session-plan" | "dsh-feedback" | "codex-feedback" | "claude-plugins")
                || op.binding.key.is_goal()) && op.consumes_draft())
            && self.draft.generation == op.generation
            && self.draft.version == op.version;
        let permission = op.changes_policy();
        let remaining = if consume && op.binding.key.id == "compact" && self.spec.provider == ProviderId::Antigravity {
            let start = if outcome == OperationOutcome::CompactedTaskUnknown {
                op.binding.args.start
            } else { op.binding.consume.end };
            self.draft.text[start..].trim_start().to_owned()
        } else { String::new() };
        let pending = self.composer.pending.take();
        let items = std::mem::take(&mut self.composer.sent_items);
        if material
            && outcome == OperationOutcome::Unknown
            && self.spec.provider == ProviderId::Antigravity
        {
            self.composer.late = pending.map(|(op, reply)| LateMaterial { op, reply, items });
        }
        if consume {
            self.set_draft(remaining);
            updates.push(ConversationUpdate::Draft(self.draft.clone()));
        }
        if (permission || matches!(self.composer.transition.operation().map(|m| m.kind),
            Some(TransitionKind::Compact | TransitionKind::Goal | TransitionKind::PlanTask)))
            && self.composer.subscribed {
            let live = self.worker.models.lock().unwrap().clone();
            self.catalog(live, updates);
        }
        self.composer.transition.settle(&receipt, outcome);
        updates.push(Composer(ComposerUpdate::Result { receipt, op_id, outcome }));
        if permission && outcome == OperationOutcome::Unknown {
            updates.extend(self.permission_notice());
        }
    }
}

#[cfg(all(test, feature = "conversation-fake"))]
mod mode_owner_tests {
    use super::*;
    use crate::protocol::{Binding, Key, PermissionFact, ClaudeMode};
    use conversation::{ConversationEvent, EventEnvelope, EventMeta};

    fn compact_op(card: &ConversationCard) -> Submit {
        Submit {
            op_id: 43, expected_turn: None, generation: card.draft.generation.clone(),
            version: card.draft.version, feedback: None, goal: None, selected_skill_token: false,
            binding: Binding {
                key: Key { connection: 7, scope: card.composer.scope, revision: card.composer.revision,
                    id: "compact".into(), source: "builtin".into(), version: "1".into() },
                token: Some(0..8), args: 8..8, consume: 0..8, follow_up: false,
            },
        }
    }

    #[test]
    fn consumed_stale_result_releases_pending_without_settling_another_operation() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = Uuid::new_v4().to_string();
        let mut owner = super::super::submit_tests::fixture(root.path(), &id, ProviderId::Claude)?;
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.subscribe();
        card.set_draft("/compact".into());
        let op = compact_op(card);
        let mode = op.mode_operation(&id).unwrap();
        card.composer.transition = ModeTransition::Applying(mode.clone());
        for stale in ["scope", "receipt", "current"] {
            let mut pending = op.clone();
            match stale {
                "scope" => pending.binding.key.scope += 1,
                "receipt" => pending.op_id += 1,
                _ => {}
            }
            let (tx, rx) = mpsc::channel();
            card.composer.pending = Some((pending, rx));
            tx.send(OperationOutcome::Rejected)?;
            let mut updates = vec![];
            card.poll_composer(&mut updates);
            assert!(card.composer.pending.is_none(), "{stale}");
            assert_eq!(updates.iter().any(|u| matches!(u, Composer(ComposerUpdate::Result { .. }))), stale == "current");
            if stale != "current" {
                assert_eq!(card.composer.transition, ModeTransition::Applying(mode.clone()));
            }
        }
        assert_eq!(card.composer.transition, ModeTransition::Idle);
        Ok(())
    }

    #[test]
    fn a03_owner_approval_question_and_draft_changes_straddle_submission() -> Result<()> {
        for outcome in [OperationOutcome::Applied, OperationOutcome::Rejected, OperationOutcome::Unknown] {
            let root = tempfile::tempdir()?;
            let id = Uuid::new_v4().to_string();
            let mut owner = super::super::submit_tests::fixture(root.path(), &id, ProviderId::Claude)?;
            let card = owner.conversation_cards.get_mut(&id).unwrap();
            card.subscribe();
            card.set_draft("/compact".into());
            let op = compact_op(card);
            let mode = op.mode_operation(&id).unwrap();
            let events = [
                ConversationEvent::ApprovalRequested { request_id:"p".into(), tool_id:None,
                    tool:"tool".into(), input:json!({}), options:vec![], supports_updated_input:false },
                ConversationEvent::QuestionRequested { request_id:"q".into(), tool_id:None,
                    questions:vec![], cancel_supported:false },
            ].map(|event| EventEnvelope { event, meta: EventMeta {
                card_id:id.clone(), provider:ProviderId::Claude, session_id:card.identity.clone().unwrap(),
                generation:card.worker_generation, sequence:1,
            }});
            for event in &events {
                card.composer.bound = Some(op.clone());
                card.composer.transition = ModeTransition::Binding(mode.clone());
                card.composer.observe(event);
                assert!(card.composer.bound.is_none());
                assert_eq!(card.composer.transition, ModeTransition::Idle);
                assert_eq!(card.draft.text, "/compact");
            }
            let (tx, rx) = mpsc::channel();
            card.composer.transition = ModeTransition::Applying(mode.clone());
            card.composer.pending = Some((op.clone(), rx));
            for event in &events { card.composer.observe(event); }
            card.set_draft("new draft".into());
            assert_eq!(card.composer.transition, ModeTransition::Applying(mode.clone()));
            let fact = PermissionFact::Claude(ClaudeMode::Default);
            card.composer.facts.observe_permission(PermissionFact::Claude(ClaudeMode::Plan));
            card.worker.models.lock().unwrap().permission = Some((card.worker_generation, fact));
            tx.send(outcome)?;
            let mut updates = vec![];
            card.poll_composer(&mut updates);
            assert_eq!(card.draft.text, "new draft");
            assert_eq!(card.composer.facts.permission, Some(fact));
            assert!(!card.composer.facts.plan.active());
            assert!(updates.iter().any(|u| matches!(u, Composer(ComposerUpdate::Result {
                receipt, op_id:43, outcome:got }) if *receipt == mode.receipt && *got == outcome)));
            if outcome == OperationOutcome::Unknown {
                assert_eq!(card.composer.transition, ModeTransition::Unconfirmed(mode));
                assert!(card.composer.uncertain.contains(&op));
            } else {
                assert_eq!(card.composer.transition, ModeTransition::Idle);
            }
            assert!(card.composer.pending.is_none());
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg(feature = "conversation-fake")]
mod goal_gate_tests {
    use super::*;
    use crate::protocol::{Binding, CommandSource, DiscoveredCommand, Discovery, GoalChoice, GoalDecision, GoalPhase, GoalUsage, GoalView, Key, PlanState};

    fn goal(card: &mut ConversationCard, phase: GoalPhase, choice: GoalChoice) -> Submit {
        let view = GoalView { ticket: "ticket".into(), phase, objective: "Keep draft".into(),
            usage: GoalUsage::Rounds { rounds: if choice == GoalChoice::Extend { 3 } else { 1 }, limit: 3 } };
        let announced = Arc::new(Discovery::Ready(vec![DiscoveredCommand {
            name: "goal".into(), source: CommandSource::DshGoal(view.clone()), skill_ticket: None,
        }]));
        let scope = Scope { provider: ProviderId::Dsh, scope_id: card.composer.scope };
        let mut catalog = Catalog::new(scope);
        catalog.replace_announcement(scope, Some(announced.clone()));
        *card.worker.discovery.lock().unwrap() = Some((card.worker_generation, announced));
        card.composer.discovery = Some(catalog);
        card.composer.subscribed = true;
        card.composer.facts.goal = Some(view);
        Submit { selected_skill_token: false, feedback: None, goal: Some(GoalDecision::Confirm(choice)),
            op_id: 71, expected_turn: None, generation: card.draft.generation.clone(), version: card.draft.version,
            binding: Binding { token: None, args: 0..0, consume: 0..0, follow_up: false,
                key: Key { connection: 1, scope: card.composer.scope, revision: card.composer.revision,
                    source: format!("dsh-goal:{}", card.composer.discovery_seq), id: "dsh-goal".into(), version: "ticket".into() } },
        }
    }

    #[test]
    fn a06_emergency_pause_keeps_attachments_and_ime_draft_but_requires_fresh_identity() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = format!("goal-pause-{}", Uuid::new_v4());
        let mut owner = super::super::submit_tests::fixture(root.path(), &id, ProviderId::Dsh)?;
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.set_draft("unfinished 中文".into());
        card.subscribe();
        card.state = EngineState::Ready { idle: false, root_running: true, waiting: false, background_tasks: 0 };
        let mut op = goal(card, GoalPhase::Active, GoalChoice::Pause);
        card.materials = super::super::materials::Tray::restored(true);
        card.composing = true;
        assert!(card.materials.occupied());
        assert!(card.validates(&op));
        let before = card.draft.text.clone();
        let updates = card.composer_request(ComposerAction::Bind(op.clone()));
        assert!(updates.iter().any(|u| matches!(u, Composer(ComposerUpdate::Bound { accepted: true, .. }))));
        assert_eq!(card.draft.text, before);
        card.set_draft("a new draft must not prevent emergency pause".into());
        assert!(card.validates(&op));
        op.binding.key.version = "stale".into();
        assert!(!card.validates(&op));
        op.binding.key.version = "ticket".into();
        card.worker_failed = true;
        assert!(!card.validates(&op));
        Ok(())
    }

    #[test]
    fn every_goal_restart_and_management_choice_retains_full_safety_gates() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = format!("goal-resume-{}", Uuid::new_v4());
        let mut owner = super::super::submit_tests::fixture(root.path(), &id, ProviderId::Dsh)?;
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.subscribe();
        let op = goal(card, GoalPhase::Paused, GoalChoice::Resume);
        assert!(card.validates(&op), "valid paused goal can resume");
        card.composer.facts.plan = PlanState::Active { prior_permission: None };
        assert!(!card.validates(&op), "A06: paused goal cannot resume while Plan is active");
        let mut extension = goal(card, GoalPhase::Blocked, GoalChoice::Extend);
        extension.goal = Some(GoalDecision::ExtendAndResume(GoalChoice::Extend));
        assert!(!card.validates(&extension));
        card.composer.facts.plan = PlanState::Off;
        assert!(card.validates(&extension));
        card.set_draft("/goal resume".into());
        let mut typed = goal(card, GoalPhase::Paused, GoalChoice::Resume);
        typed.binding.token = Some(0..5);
        typed.binding.args = 6..12;
        typed.binding.consume = 0..12;
        assert!(card.validates(&typed));
        card.composer.facts.plan = PlanState::Active { prior_permission: None };
        assert!(!card.validates(&typed));
        card.composer.facts.plan = PlanState::Off;
        for choice in [GoalChoice::Resume, GoalChoice::Clear, GoalChoice::Edit, GoalChoice::Extend] {
            let mut op = goal(card, GoalPhase::Paused, choice);
            if choice == GoalChoice::Edit { op.goal = Some(GoalDecision::InlineEdit("Changed goal".into())); }
            assert!(card.validates(&op), "{choice:?} is otherwise valid");
            card.composing = true;
            assert!(!card.validates(&op), "{choice:?} cannot bypass IME");
            card.composing = false;
            card.materials = super::super::materials::Tray::restored(true);
            assert!(!card.validates(&op), "{choice:?} cannot bypass attachments");
            card.materials = Default::default();
        }
        let op = goal(card, GoalPhase::Paused, GoalChoice::Resume);
        card.composer.uncertain.push(op.clone());
        assert!(!card.validates(&op), "unknown resume must not retry");
        Ok(())
    }

    #[test]
    fn session_permission_switch_and_goal_pill_allow_restored_draft_with_file_paths() -> Result<()> {
        use crate::protocol::{ClaudeMode, PermissionFact};
        let root = tempfile::tempdir()?;
        let id = format!("restored-path-draft-{}", Uuid::new_v4());
        let mut owner = super::super::submit_tests::fixture(root.path(), &id, ProviderId::Claude)?;
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.subscribe();
        let draft = "已批准开工。仅改 src/engine.js 与 src/thresholds.js 边界开关。";
        card.set_draft(draft.into());
        card.history = super::super::draft_edits::History::restored(draft);
        assert!(
            !card.history.uncertain.is_empty(),
            "restored draft with relative paths records slash offsets in history.uncertain"
        );

        let plan = PermissionFact::Claude(ClaudeMode::Plan);
        {
            let mut live = card.worker.models.lock().unwrap();
            live.permission = Some((card.worker_generation, plan));
            live.material_scope = Some("1".into());
        }
        let mut updates = Vec::new();
        card.poll_composer(&mut updates);

        // Exiting Plan mode via pill/menu is a pure session switch and must not be
        // blocked by slashes inside a restored draft.
        let mut exit_plan = Submit {
            op_id: 10,
            expected_turn: None,
            generation: card.draft.generation.clone(),
            version: card.draft.version,
            feedback: None,
            goal: None,
            selected_skill_token: false,
            binding: Binding {
                key: Key {
                    connection: 1,
                    scope: card.composer.scope,
                    revision: card.composer.revision,
                    id: "permission-value".into(),
                    source: "plan".into(),
                    version: "default".into(),
                },
                token: None,
                args: 0..0,
                consume: 0..0,
                follow_up: false,
            },
        };
        exit_plan.confirm_policy();
        assert!(
            card.validates(&exit_plan),
            "exiting Plan mode must succeed even when a restored draft contains file paths"
        );

        // After switching to default permission, submitting that same restored prose draft
        // via Goal Mode pill (no slash token) must succeed; ambiguous leading slash must fail.
        let default_perm = PermissionFact::Claude(ClaudeMode::Default);
        {
            let mut live = card.worker.models.lock().unwrap();
            live.permission = Some((card.worker_generation, default_perm));
            live.material_scope = Some("2".into());
        }
        let view = GoalView {
            ticket: "goal-ticket".into(),
            phase: GoalPhase::Inactive,
            objective: String::new(),
            usage: GoalUsage::Native { can_query: true },
        };
        let items = Arc::new(Discovery::Ready(vec![DiscoveredCommand {
            name: "goal".into(),
            source: CommandSource::NativeGoal(view),
            skill_ticket: None,
        }]));
        let scope = Scope {
            provider: ProviderId::Claude,
            scope_id: card.composer.scope,
        };
        let mut catalog = Catalog::new(scope);
        catalog.replace_announcement(scope, Some(items.clone()));
        *card.worker.discovery.lock().unwrap() = Some((card.worker_generation, items));
        card.composer.discovery_seq = 3;
        card.composer.discovery = Some(catalog);
        card.poll_composer(&mut updates);

        let goal_op = Submit {
            op_id: 11,
            expected_turn: None,
            generation: card.draft.generation.clone(),
            version: card.draft.version,
            feedback: None,
            goal: Some(GoalDecision::NewObjective(GoalChoice::StartNative)),
            selected_skill_token: false,
            binding: Binding {
                key: Key {
                    connection: 1,
                    scope: card.composer.scope,
                    revision: card.composer.revision,
                    id: "native-goal".into(),
                    source: format!("native-goal:{}", card.composer.discovery_seq),
                    version: "goal-ticket".into(),
                },
                token: None,
                args: 0..card.draft.text.len(),
                consume: 0..card.draft.text.len(),
                follow_up: false,
            },
        };
        assert!(
            card.validates(&goal_op),
            "Goal pill submit must accept restored plain-text draft containing file paths"
        );

        let ambiguous = "/foo/bar check this";
        card.set_draft(ambiguous.into());
        card.history = super::super::draft_edits::History::restored(ambiguous);
        let ambiguous_op = Submit {
            op_id: 12,
            generation: card.draft.generation.clone(),
            version: card.draft.version,
            binding: Binding {
                args: 0..card.draft.text.len(),
                consume: 0..card.draft.text.len(),
                ..goal_op.binding.clone()
            },
            ..goal_op
        };
        assert!(
            !card.validates(&ambiguous_op),
            "Goal pill submit must still reject restored draft starting with an ambiguous slash"
        );
        Ok(())
    }

    #[test]
    fn locked_subscribe_publishes_saved_outbox_drafts_after_gate_unlocks() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = Uuid::new_v4().to_string();
        let draft_path = conversation_mode_path(root.path(), &id).with_extension("drafts");
        std::fs::create_dir_all(draft_path.parent().unwrap())?;
        std::fs::write(
            &draft_path,
            serde_json::json!([
                {"id": "d1", "text": "A：管理层变更摘要", "view": {}, "reattach": false, "uncertain": false},
                {"id": "d2", "text": "B：暂存日志调整", "view": {}, "reattach": false, "uncertain": false}
            ])
            .to_string(),
        )?;

        let mut owner = super::super::submit_tests::fixture(root.path(), &id, ProviderId::Claude)?;
        let card = owner.conversation_cards.get_mut(&id).unwrap();
        card.outbox = super::super::outbox::Outbox::load(root.path(), &id);
        card.gate.status = Some(RestoreStatus::Checking);
        card.composer.scope = 0;

        // Subscribing while restore gate is locked returns nothing yet.
        assert!(card.subscribe().is_empty());

        // Once restore gate unlocks, first poll_composer must publish both catalog and saved drafts.
        card.gate.status = None;
        let mut updates = Vec::new();
        card.poll_composer(&mut updates);
        let drafts = updates.iter().find_map(|u| match u {
            ConversationUpdate::Composer(ComposerUpdate::Drafts { rows, .. }) => Some(rows),
            _ => None,
        });
        let rows = drafts.expect("saved drafts must publish on first catalog after restore gate unlocks");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].status, crate::protocol::DraftStatus::Saved);
        assert_eq!(rows[1].status, crate::protocol::DraftStatus::Saved);
        assert!(rows[0].text.contains("A：管理层变更摘要"));
        assert!(rows[1].text.contains("B：暂存日志调整"));
        Ok(())
    }
}
