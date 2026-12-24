use super::{AdapterError, EventMeta, ProviderId};

/// Closed intents only. Never accept a client method, command line or prompt.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum CheckedAction {
    Permission { from: crate::protocol::PermissionFact },
    PermissionTarget { from: crate::protocol::PermissionFact, target: String },
    CodexProfile { from: crate::protocol::PermissionFact, target: crate::protocol::CodexProfile },
    ClaudeSetModel {
        model: String,
    },
    ClaudeSetEffort {
        effort: String,
    },
    ClaudeCompact { summary: Option<String> },
    ClaudeRename(String),
    ClaudeReloadPlugins,
    AntigravityCompact { revision: u64, task: Option<String> },
    AntigravityPlan { revision: u64, task: String },
    AntigravityUsage { revision: u64 },
    // Owner-only restore of a verified same-session CLI setting. Never
    // addressable by a draft, menu entry or a caller-supplied option.
    RestoreAgAuto,
    CodexCompact,
    CodexReview(crate::protocol::ReviewTarget),
    CodexSetting {
        option: String,
        value: String,
    },
    NativeMaterials,
    Turn {
        turn: String,
        guidance: Option<String>,
    },
    Skill {
        name: String,
        text: String,
        version: String,
    },
    AntigravitySetConfig {
        option_id: String,
        value: String,
    },
    DshCompact,
    DshArchive { offset: u64, folder: String },
    CodexFeedback(crate::protocol::FeedbackNote),
    DshFeedback { preview: crate::protocol::FeedbackPreview, note: crate::protocol::FeedbackNote },
    SessionPlan { active: bool },
    DshPlanTask { task: String },
    SessionGoal { choice: crate::protocol::GoalChoice, objective: String },
    DshSetting { option: String, value: String },
}

impl CheckedAction {
    fn valid_for(&self, provider: ProviderId) -> bool {
        let present = |s: &str| !s.trim().is_empty();
        match self {
            Self::Permission { from } => from.plan_change(provider).is_some(),
            Self::PermissionTarget { from, target } => from
                .permission_mode_id(provider)
                .is_some_and(|source| from.allows_permission_transition(provider, source, target)),
            Self::RestoreAgAuto => provider == ProviderId::Antigravity,
            Self::CodexProfile { from, target } => {
                provider == ProviderId::Codex
                    && from
                        .codex_profile()
                        .is_some_and(|current| current != *target)
            }
            Self::ClaudeSetEffort { effort } => provider == ProviderId::Claude && present(effort),
            Self::ClaudeSetModel { model } => provider == ProviderId::Claude && present(model),
            Self::ClaudeRename(text)=>provider==ProviderId::Claude && present(text)
                && text.len()<=512 && text==text.trim() && !text.chars().any(char::is_control)
                && !text.starts_with(['-','/']),
            Self::ClaudeReloadPlugins => provider == ProviderId::Claude,
            Self::ClaudeCompact { summary } => provider == ProviderId::Claude
                && summary.as_deref().is_none_or(|s| present(s) && !s.contains(['\r', '\n', '\0'])),
            Self::AntigravityPlan { revision, task } => provider == ProviderId::Antigravity
                && *revision != 0 && crate::protocol::valid_antigravity_plan_task(task),
            Self::AntigravityUsage { revision } => provider == ProviderId::Antigravity && *revision != 0,
            Self::AntigravityCompact { revision, task } => provider == ProviderId::Antigravity
                && *revision != 0 && task.as_deref().is_none_or(|s|
                    s.trim() == s && crate::protocol::valid_compact_task(s)),
            Self::Turn { turn, guidance } => present(turn) && match provider {
                ProviderId::Codex => true,
                ProviderId::Claude | ProviderId::Antigravity | ProviderId::Dsh => guidance.is_none(),
            },
            Self::NativeMaterials => matches!(
                provider,
                ProviderId::Claude | ProviderId::Codex | ProviderId::Dsh | ProviderId::Antigravity
            ),
            Self::CodexSetting { option, value } => {
                provider == ProviderId::Codex
                    && match option.as_str() {
                        "serviceTier" => matches!(value.as_str(), "default" | "priority"),
                        "model" | "effort" => present(value),
                        _ => false,
                    }
            }
            Self::CodexCompact | Self::CodexReview(_) => provider == ProviderId::Codex,
            Self::Skill {
                name,
                text,
                version,
            } => {
                matches!(provider, ProviderId::Codex | ProviderId::Dsh | ProviderId::Claude | ProviderId::Antigravity)
                    && present(name) && present(text) && present(version)
            }
            Self::AntigravitySetConfig { option_id, value } => {
                provider == ProviderId::Antigravity && present(option_id) && present(value)
            }
            Self::DshCompact => provider == ProviderId::Dsh,
            Self::DshPlanTask { task } => provider == ProviderId::Dsh
                && task == task.trim() && crate::protocol::valid_plan_task(task),
            Self::DshArchive { folder, .. } => provider == ProviderId::Dsh
                && folder.strip_prefix("matou-export-")
                    .is_some_and(|id| id.len() == 24 && id.bytes().all(|b| b.is_ascii_alphanumeric())),
            Self::CodexFeedback(note) => provider==ProviderId::Codex && note.valid(),
            Self::DshFeedback { preview, note } => provider == ProviderId::Dsh
                && note.valid() && preview.include_history == note.include_history,
            Self::SessionGoal { choice, objective } if matches!(provider, ProviderId::Claude | ProviderId::Antigravity) => {
                use crate::protocol::GoalChoice::*;
                match choice {
                    StartNative => present(objective) && objective.trim() == objective
                        && objective.len() <= 16*1024 && !objective.contains('\0')
                        && !objective.lines().any(|line|line.trim_start().starts_with('/'))
                        && !matches!(objective.split_whitespace().next().unwrap_or("").to_ascii_lowercase().as_str(),
                            "clear"|"resume"|"stop"|"cancel"|"pause"|"status"|"show"|"edit"|"off"|"reset"),
                    Clear | Read => provider == ProviderId::Claude && objective.is_empty(),
                    _ => false,
                }
            }
            Self::SessionPlan { .. } | Self::SessionGoal { .. } =>
                matches!(provider, ProviderId::Dsh | ProviderId::Codex),
            Self::DshSetting { option, value } => provider == ProviderId::Dsh
                && matches!(option.as_str(), "model" | "effort")
                && present(value),
        }
    }
}

/// The worker rechecks the authorized selection
/// in the current scope after draining events and checking outstanding requests.
pub struct CheckedOperation {
    op_id: String,
    meta: EventMeta,
    source: String,
    action: CheckedAction,
    material: Option<crate::owner::materials::Write>,
}

impl CheckedOperation {
    pub(crate) fn permission_target(
        meta: EventMeta,
        op_id: String,
        source: String,
        from: crate::protocol::PermissionFact,
        target: String,
    ) -> Self {
        Self {
            meta,
            op_id,
            source,
            action: CheckedAction::PermissionTarget { from, target },
            material: None,
        }
    }

    pub(crate) fn codex_profile(
        meta: EventMeta,
        op_id: String,
        source: String,
        from: crate::protocol::PermissionFact,
        target: crate::protocol::CodexProfile,
    ) -> Self {
        Self {
            meta,
            op_id,
            source,
            action: CheckedAction::CodexProfile { from, target },
            material: None,
        }
    }

    pub(in crate::conversation) fn restore_ag_auto(
        meta: EventMeta,
        op_id: String,
        source: String,
    ) -> Self {
        Self {
            meta,
            op_id,
            source,
            action: CheckedAction::RestoreAgAuto,
            material: None,
        }
    }

    pub(crate) fn permission(
        meta: EventMeta, op_id: String, source: String, from: crate::protocol::PermissionFact,
    ) -> Self {
        Self { meta, op_id, source, action: CheckedAction::Permission { from }, material: None }
    }

    pub(crate) fn skill(
        meta: EventMeta,
        op_id: String,
        source: String,
        name: String,
        version: String,
        text: String,
    ) -> Self {
        Self {
            meta,
            op_id,
            source,
            action: CheckedAction::Skill {
                name,
                version,
                text,
            },
            material: None,
        }
    }

    pub(crate) fn model(
        meta: EventMeta,
        id: String,
        models: &crate::protocol::ModelOptions,
        value: String,
    ) -> Self {
        let provider = meta.provider;
        Self {
            op_id: id,
            meta,
            source: models.source.clone(),
            action: match models.option.as_str() {
                "effort" if provider == ProviderId::Claude => {
                    CheckedAction::ClaudeSetEffort { effort: value }
                }
                "model" if provider == ProviderId::Claude => {
                    CheckedAction::ClaudeSetModel { model: value }
                }
                _ if provider == ProviderId::Codex => CheckedAction::CodexSetting {
                    option: models.option.clone(),
                    value,
                },
                _ if provider == ProviderId::Dsh => CheckedAction::DshSetting {
                    option: models.option.clone(),
                    value,
                },
                _ => CheckedAction::AntigravitySetConfig {
                    option_id: if models.option == "effort" {
                        "thought_level".into()
                    } else {
                        models.option.clone()
                    },
                    value,
                },
            },
            material: None,
        }
    }
    pub(crate) fn turn(
        meta: EventMeta,
        id: String,
        turn: String,
        guidance: Option<String>,
    ) -> Self {
        Self {
            op_id: id,
            meta,
            source: "turn".into(),
            action: CheckedAction::Turn { turn, guidance },
            material: None,
        }
    }
    pub(crate) fn materials(
        meta: EventMeta,
        id: String,
        write: crate::owner::materials::Write,
    ) -> Self {
        Self {
            op_id: id,
            meta,
            source: "owner".into(),
            action: CheckedAction::NativeMaterials,
            material: Some(write),
        }
    }
    /// The SDK has taken the outbound blocks. Poll only with the original
    /// identity and operation id, never retain a second sendable copy.
    pub(in crate::conversation) fn into_material_receipt(mut self) -> Self {
        debug_assert!(matches!(self.action, CheckedAction::NativeMaterials));
        self.material = None;
        self
    }

    /// Deferred senders must recheck this grant at publication, after queueing.
    pub(crate) fn material_grant_check(
        &self,
    ) -> Result<impl Fn() -> bool + Send + use<>, AdapterError> {
        let denied = || AdapterError::unsupported("material_grant");
        self.material.as_ref().ok_or_else(denied)?
            .grant_is_current().map_err(|_| denied())
    }

    pub(crate) fn has_image(&self) -> bool {
        self.material.as_ref().is_some_and(|w| w.has_image())
    }
    pub(crate) fn path_destination(&self) -> Option<&crate::conversation::codex::PathDestination> {
        self.material.as_ref()?.destination.as_deref()
    }

    pub(crate) fn check_material_scope(&self, live: &str) -> Result<(), AdapterError> {
        if self.material.as_ref().and_then(|w| w.scope.as_deref()).is_some_and(|s| s != live) {
            return Err(AdapterError::unsupported("expired material destination"));
        }
        Ok(())
    }

    pub(crate) fn material_blocks(
        &self,
        live: &EventMeta,
    ) -> Result<serde_json::Value, AdapterError> {
        self.check_target(live, "owner", &CheckedAction::NativeMaterials)?;
        let denied = || AdapterError::unsupported("material_grant");
        let write = self
            .material
            .as_ref()
            .filter(|w| w.matches_connection(live))
            .ok_or_else(denied)?;
        let blocks = write.blocks(self.op_id()).map_err(|_| denied())?;
        if blocks.as_array().is_none_or(Vec::is_empty) {
            return Err(denied());
        }
        Ok(blocks)
    }
    pub(crate) fn compact(meta: EventMeta, id: String) -> Self {
        Self {
            op_id: id,
            meta,
            source: "thread/compact/start".into(),
            action: CheckedAction::CodexCompact,
            material: None,
        }
    }
    pub(crate) fn claude_compact(meta: EventMeta, id: String, summary: Option<String>) -> Self {
        Self {
            op_id: id,
            meta,
            source: "claude/compact".into(),
            action: CheckedAction::ClaudeCompact { summary },
            material: None,
        }
    }
    pub(crate) fn claude_plugins(meta: EventMeta, id: String, source: String) -> Self {
        Self { op_id: id, meta, source, action: CheckedAction::ClaudeReloadPlugins, material: None }
    }
    pub(crate) fn review(meta: EventMeta, id: String, source: String, target: crate::protocol::ReviewTarget) -> Self {
        Self { op_id: id, meta, source, action: CheckedAction::CodexReview(target), material: None }
    }
    pub(crate) fn dsh_compact(meta: EventMeta, id: String, source: String) -> Self {
        Self { op_id: id, meta, source, action: CheckedAction::DshCompact, material: None }
    }
    pub(crate) fn antigravity_usage(meta: EventMeta, id: String, revision: u64) -> Self {
        Self { op_id: id, meta, source: "acp/usage".into(),
            action: CheckedAction::AntigravityUsage { revision }, material: None }
    }
    pub(crate) fn antigravity_plan(meta: EventMeta, id: String, revision: u64, task: String) -> Self {
        Self {
            op_id: id, meta, source: "acp/plan".into(),
            action: CheckedAction::AntigravityPlan { revision, task }, material: None,
        }
    }
    pub(crate) fn antigravity_compact(meta: EventMeta, id: String, revision: u64, task: Option<String>) -> Self {
        Self {
            op_id: id, meta, source: "acp/compact".into(),
            action: CheckedAction::AntigravityCompact { revision, task }, material: None,
        }
    }

    pub(crate) fn dsh_archive(meta: EventMeta, id: String, source: String, offset: u64, folder: String) -> Self {
        Self { op_id: id, meta, source, action: CheckedAction::DshArchive { offset, folder }, material: None }
    }

    pub(crate) fn codex_feedback(meta:EventMeta,id:String,source:String,note:crate::protocol::FeedbackNote)->Self{
        Self{op_id:id,meta,source,action:CheckedAction::CodexFeedback(note),material:None}
    }
    pub(crate) fn dsh_feedback(meta: EventMeta, id: String, source: String,
        preview: crate::protocol::FeedbackPreview, note: crate::protocol::FeedbackNote) -> Self {
        Self { op_id: id, meta, source, action: CheckedAction::DshFeedback { preview, note }, material: None }
    }
    pub(crate) fn claude_title(meta: EventMeta, id: String, source:String, title:String)->Self{
        Self{op_id:id, meta, source,action:CheckedAction::ClaudeRename(title),material:None}
    }
    pub(crate) fn session_plan(meta: EventMeta, id: String, source: String, active: bool) -> Self {
        Self { op_id: id, meta, source, action: CheckedAction::SessionPlan { active }, material: None }
    }

    pub(crate) fn dsh_plan_task(meta: EventMeta, id: String, source: String, task: String) -> Self {
        Self { op_id: id, meta, source, action: CheckedAction::DshPlanTask { task }, material: None }
    }
    pub(crate) fn session_goal(meta: EventMeta, id: String, source: String,
        choice: crate::protocol::GoalChoice, objective: String) -> Self {
        Self { op_id: id, meta, source, action: CheckedAction::SessionGoal { choice, objective }, material: None }
    }
    pub(crate) fn pauses_goal(&self) -> bool {
        matches!(self.action, CheckedAction::SessionGoal { choice: crate::protocol::GoalChoice::Pause, .. })
    }
    pub(crate) fn meta(&self) -> &EventMeta {
        &self.meta
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        op_id: &str,
        meta: EventMeta,
        source: &str,
        action: CheckedAction,
    ) -> Self {
        Self {
            op_id: op_id.into(),
            meta,
            source: source.into(),
            action,
            material: None,
        }
    }

    pub fn op_id(&self) -> &str {
        &self.op_id
    }
    pub fn source(&self) -> &str {
        &self.source
    }
    pub(crate) fn action(&self) -> &CheckedAction {
        &self.action
    }

    /// Use the actual running connection. Sequence identifies a frame, not a run.
    pub fn check_connection(&self, live: &EventMeta) -> Result<(), AdapterError> {
        if self.meta.provider != live.provider
            || self.meta.card_id != live.card_id
            || self.meta.session_id != live.session_id
            || self.meta.generation != live.generation
            || [self.op_id(), self.source(), &live.card_id, &live.session_id]
                .iter()
                .any(|s| s.trim().is_empty())
            || !self.action().valid_for(live.provider)
        {
            return Err(AdapterError::unsupported("checked_connection"));
        }
        Ok(())
    }

    /// Compare against independently obtained live data, never the operation itself.
    /// If the provider cannot bind that target through execution, reject the action.
    pub(crate) fn check_target(
        &self,
        live: &EventMeta,
        source: &str,
        action: &CheckedAction,
    ) -> Result<(), AdapterError> {
        self.check_connection(live)?;
        if self.source() != source || self.action() != action {
            return Err(AdapterError::unsupported("checked_target"));
        }
        Ok(())
    }

    pub(crate) fn ack(&self, accepted: bool, native_id: Option<String>) -> DispatchAck {
        DispatchAck {
            op_id: self.op_id.clone(),
            native_id: native_id.filter(|id| !id.trim().is_empty()),
            accepted,
            images: None,
        }
    }

    pub(crate) fn image_positions(&self, blocks: &serde_json::Value) -> Option<Vec<(String, usize)>> {
        let mut ids = self.material.as_ref()?.preview_ids();
        let mut positions = Vec::new();
        let mut offset = 0;
        for block in blocks.as_array()? {
            match block["type"].as_str()? {
                "text" => offset += block["text"].as_str()?.len(),
                "image" => {
                    positions.push((ids.next()?, offset));
                    offset += "[图片]".len();
                }
                _ => return None,
            }
        }
        (!positions.is_empty() && ids.next().is_none()).then_some(positions)
    }
}

/// Acceptance only. Business outcomes require a separate correlated OperationFact.
#[derive(Debug)]
pub struct DispatchAck {
    op_id: String,
    native_id: Option<String>,
    accepted: bool,
    pub(crate) images: Option<crate::protocol::SentImages>,
}

impl DispatchAck {
    pub(crate) fn with_images(mut self, generation: u64, message: String, positions: Option<Vec<(String, usize)>>) -> Self {
        self.images = positions.map(|positions| crate::protocol::SentImages { generation, message, positions });
        self
    }
    pub fn op_id(&self) -> &str {
        &self.op_id
    }
    pub fn native_id(&self) -> Option<&str> {
        self.native_id.as_deref()
    }
    pub fn accepted(&self) -> bool {
        self.accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Adapter, EventMeta, ProviderId, fake::FakeAdapter};

    fn meta(provider: ProviderId) -> EventMeta {
        EventMeta {
            provider,
            card_id: "card".into(),
            session_id: "session".into(),
            generation: 7,
            sequence: 1,
        }
    }

    #[test]
    fn default_dyn_adapter_never_sends_checked_actions() {
        use CheckedAction::*;
        for (provider, action) in [
            (
                ProviderId::Claude,
                ClaudeSetModel {
                    model: "chosen".into(),
                },
            ),
            (ProviderId::Codex, CodexCompact),
            (
                ProviderId::Codex,
                Skill {
                    name: "tool".into(),
                    text: "$tool".into(),
                    version: "2".into(),
                },
            ),
            (
                ProviderId::Antigravity,
                AntigravitySetConfig {
                    option_id: "model".into(),
                    value: "chosen".into(),
                },
            ),
            (ProviderId::Dsh, DshCompact),
        ] {
            let mut fake = FakeAdapter::bound(provider, "card".into(), "session".into());
            let calls = fake.calls();
            let adapter: &mut dyn Adapter = &mut fake;
            adapter.set_generation(7);
            let op = CheckedOperation::for_test("local", meta(provider), "source", action);
            op.check_connection(&meta(provider)).unwrap();
            assert_eq!(
                adapter.execute_checked(&op).unwrap_err().code,
                "unsupported"
            );
            assert!(calls.lock().unwrap().sent.is_empty());
        }
    }

    #[test]
    fn connection_tracks_run_not_frame_and_requires_the_right_action_family() {
        let current = meta(ProviderId::Codex);
        let op = CheckedOperation::for_test(
            "op",
            current.clone(),
            "controls",
            CheckedAction::CodexCompact,
        );
        op.check_connection(&EventMeta {
            sequence: 2,
            ..current.clone()
        })
        .unwrap();
        for other in [
            EventMeta {
                provider: ProviderId::Dsh,
                ..current.clone()
            },
            EventMeta {
                card_id: "other".into(),
                ..current.clone()
            },
            EventMeta {
                session_id: "other".into(),
                ..current.clone()
            },
            EventMeta {
                generation: 8,
                ..current.clone()
            },
        ] {
            assert!(op.check_connection(&other).is_err());
        }
        let wrong = CheckedOperation::for_test(
            "op",
            current.clone(),
            "controls",
            CheckedAction::DshCompact,
        );
        assert!(wrong.check_connection(&current).is_err());
    }

    #[test]
    fn same_name_cannot_replace_selected_skill_or_its_version() {
        let current = meta(ProviderId::Codex);
        let skill = |body: &str, version: &str| CheckedAction::Skill {
            name: "lint".into(),
            text: body.into(),
            version: version.into(),
        };
        let op = CheckedOperation::for_test("op", current.clone(), "project", skill("$lint b", "1"));
        op.check_target(&current, "project", &skill("$lint b", "1"))
            .unwrap();
        let other = EventMeta {
            session_id: "other".into(),
            ..current.clone()
        };
        assert!(
            op.check_target(&other, "project", &skill("$lint b", "1"))
                .is_err()
        );
        assert!(
            op.check_target(&current, "user", &skill("$lint b", "1"))
                .is_err()
        );
        assert!(
            op.check_target(&current, "project", &skill("$lint a", "1"))
                .is_err()
        );
        assert!(
            op.check_target(&current, "project", &skill("$lint b", "2"))
                .is_err()
        );
        for invalid in [skill("", "1"), skill("$lint b", " ")] {
            let bad = CheckedOperation::for_test("op", current.clone(), "project", invalid);
            assert!(bad.check_connection(&current).is_err());
        }
    }

    #[test]
    fn acknowledgement_only_correlates_acceptance() {
        let op = CheckedOperation::for_test(
            "local",
            meta(ProviderId::Codex),
            "controls",
            CheckedAction::CodexCompact,
        );
        for (input, expected) in [
            (None, None),
            (Some(" native "), Some(" native ")),
            (Some(""), None),
            (Some("  "), None),
        ] {
            let ack = op.ack(true, input.map(String::from));
            assert_eq!(ack.op_id(), "local");
            assert!(ack.accepted());
            assert_eq!(ack.native_id(), expected);
        }
        assert!(!op.ack(false, None).accepted());
    }

    #[test]
    fn blank_native_id_keeps_acceptance_without_proving_completion() {
        use crate::conversation::composer::operation::{
            Event, ExpectedEvidence, Operation, OperationFact, Progress, Registration, Request,
        };
        use crate::protocol::ConversationDraft;

        let op = CheckedOperation::for_test(
            "local",
            meta(ProviderId::Codex),
            "controls",
            CheckedAction::CodexCompact,
        );
        let draft = ConversationDraft {
            view: Default::default(),
            generation: "draft".into(),
            version: 1,
            text: "/compact".into(),
        };
        let request = Request {
            op_id: op.op_id().into(),
            scope_id: "scope".into(),
            action: "compact".into(),
            target: "boundary".into(),
            expected: ExpectedEvidence::CorrelatedCompletion,
            consume: Some(0..draft.text.len()),
        };
        let mut operations = Default::default();
        assert_eq!(
            Operation::register(&mut operations, request, &draft),
            Registration::New
        );
        let ack = op.ack(true, Some("  ".into()));
        assert!(ack.accepted());
        let pending = operations.get_mut(ack.op_id()).unwrap();
        let mut fact = OperationFact {
            op_id: ack.op_id(),
            scope_id: "scope",
            action: "compact",
            native_id: ack.native_id(),
            event: Event::Accepted,
        };
        assert_eq!(pending.observe(&fact), Progress::Accepted);
        fact.event = Event::Applied;
        assert_eq!(pending.observe(&fact), Progress::Unknown);
        assert!(!pending.can_consume(&draft));
    }

    #[test]
    fn default_rejection_writes_no_model_or_permission_controls() {
        use crate::conversation::{
            StartSpec,
            claude::{ClaudeAdapter, ClaudeLaunch},
        };
        use std::fs;

        // FakeAdapter ignores both setters. The offline peer records every input frame.
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("frames.jsonl");
        let mut launch = ClaudeLaunch {
            executable: "node".into(),
            args: vec![crate::conversation::claude::write_test_peer(dir.path())],
            inherit_env: false,
            env: [
                ("MATOU_FIXTURE_LOG".into(), log.clone().into_os_string()),
                (
                    "CLAUDE_CONFIG_DIR".into(),
                    dir.path().as_os_str().to_owned(),
                ),
                ("MATOU_FIXTURE_SETTING".into(), "fixture-setting".into()),
                (
                    "ANTHROPIC_BASE_URL".into(),
                    "https://fixture.invalid".into(),
                ),
                ("ANTHROPIC_AUTH_TOKEN".into(), "fixture-token".into()),
                ("ANTHROPIC_API_KEY".into(), "fixture-key".into()),
            ]
            .into(),
        };
        for key in ["PATH", "SystemRoot"] {
            if let Some(value) = std::env::var_os(key) {
                launch.env.insert(key.into(), value);
            }
        }
        let mut live = meta(ProviderId::Claude);
        let spec = StartSpec {
            provider: live.provider,
            card_id: live.card_id.clone(),
            generation: live.generation,
            cwd: dir.path().into(),
        };
        let mut adapter = ClaudeAdapter::new(launch, spec.clone());
        live.session_id = adapter.start(spec).unwrap();
        let before = fs::metadata(&log).unwrap().len();
        assert!(before > 0);
        let op = CheckedOperation::for_test(
            "local",
            live,
            "unverified",
            CheckedAction::ClaudeSetModel {
                model: "fixture-model".into(),
            },
        );
        assert_eq!(
            adapter.execute_checked(&op).unwrap_err().code,
            "unsupported"
        );
        adapter.shutdown().unwrap();
        assert_eq!(fs::metadata(log).unwrap().len(), before);
    }
}
